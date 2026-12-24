//! Something heard by itself: thirty seconds of a song that isn't here, or a file that waits for
//! a check. What happens when is core's (`nexus_core::nexus::asks::Sampler`). It is played by a
//! player of its own, made for each and gone with it: it is never in the queue, so it is no play,
//! in no stats, and nothing a Jam or a linked device is told of.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use nexus_core::nexus::asks::{RowId, SampleDo, SampleMark, Sampled, Sampler, Setting, Sound, Trouble};
use slint::{ComponentHandle, Model};

use super::{Controller, Route, post};
use crate::asks::{Client, sound::SoundAt};
use crate::audio::engine::{Engine, Event, TrackRequest};
use crate::ui;

#[derive(Default)]
pub(super) struct Sampling {
    sampler: RefCell<Sampler>,
    /// What plays it.
    engine: RefCell<Option<Engine>>,
    /// Whether the buttons were there when last looked.
    offered: Cell<bool>,
}

/// By when a player that is let go of has given its device back: it is waited for no longer.
const GONE: Duration = Duration::from_millis(400);

fn number(mark: SampleMark) -> i32 {
    match mark {
        SampleMark::Quiet => 0,
        SampleMark::Asking => 1,
        SampleMark::Playing => 2,
    }
}

impl Controller {
    fn sample_setting(&self) -> Setting {
        Setting {
            offline: self.is_offline(),
            in_car: false,
            steering: self.link_steering(),
            // (Paused for a preview, a Jam that is had here would stop for everybody in it.)
            in_jam: self.in_a_jam() || self.ui.global::<ui::Jam>().get_on(),
        }
    }

    /// Whether a file that waits for a check can be listened to.
    pub(super) fn samples_offered(&self) -> bool {
        self.sample_setting().offers()
    }

    /// Whether thirty seconds of a song can be heard.
    pub(super) fn clips_offered(&self) -> bool {
        self.samples_offered() && crate::nexus::asks_more() && crate::requests::current().is_some()
    }

    pub(super) fn sample_mark(&self, what: &Sampled) -> SampleMark {
        self.sampling.sampler.borrow().mark(what)
    }

    pub(super) fn press_sample(self: &Rc<Self>, what: Sampled) {
        let does = self.sampling.sampler.borrow_mut().press(what, self.sample_setting());
        self.do_samples(does);
    }

    pub(super) fn leave_sample(self: &Rc<Self>, what: &Sampled) {
        let does = self.sampling.sampler.borrow_mut().leave(what);
        self.do_samples(does);
    }

    pub(super) fn leave_samples_of(self: &Rc<Self>, row: RowId) {
        let does = self.sampling.sampler.borrow_mut().leave_row(row);
        self.do_samples(does);
    }

    /// The person's own music begins, whoever began it, or is to stay quiet; or they signed out.
    pub(crate) fn silence_samples(self: &Rc<Self>) {
        let does = self.sampling.sampler.borrow_mut().silence();
        self.do_samples(does);
    }

    /// Looked at with the player's clock: offline, a Jam, or another device being steered.
    pub(crate) fn sampling_tick(self: &Rc<Self>) {
        let does = self.sampling.sampler.borrow_mut().moved(self.sample_setting());
        self.do_samples(does);
        if let Some(buttons) = self.sample_buttons() {
            let does = self.sampling.sampler.borrow_mut().on_page(&buttons);
            self.do_samples(does);
        }
        let offered = self.clips_offered();
        if self.sampling.offered.replace(offered) != offered || self.ui.global::<ui::View>().get_samples_offered() != self.samples_offered() {
            self.show_samples();
        }
    }

    /// All on the page that has a button to hear it by, in view or scrolled away. None: the page
    /// is being read, and there is no telling yet.
    fn sample_buttons(&self) -> Option<Vec<Sampled>> {
        let view = self.ui.global::<ui::View>();
        let route = self.current_route();
        // (These are drawn without a page, and what is not shown has no buttons.)
        if matches!(route, Some(Route::Settings | Route::Lyrics | Route::NowPlaying)) || !view.get_error().is_empty() { return Some(Vec::new()); }
        let page = self.page.borrow();
        let reading = view.get_loading() || page.beyond.as_ref().is_some_and(|found| !found.done)
            || (route == Some(Route::Requests) && !self.asking.known.borrow().ready());
        if reading { return None; }
        let clips = page.offers.iter().filter(|offer| self.clip_of(offer).0).filter_map(clip);
        Some(page.held.iter().map(|file| Sampled::Held(file.this.clone())).chain(clips).collect())
    }

    /// The server's hello said that it has more, or no longer.
    pub(crate) fn asks_more_changed(self: &Rc<Self>) {
        self.redraw_suggested();
        self.show_samples();
    }

    fn do_samples(self: &Rc<Self>, does: Vec<SampleDo>) {
        if does.is_empty() { return; }
        for what in does {
            match what {
                SampleDo::Ask(turn, call) => self.ask_for_sample(turn, call),
                SampleDo::Stop => self.end_sample(),
                SampleDo::PauseOwn => self.set_playing_here(false),
                SampleDo::Play(turn, sound) => self.play_sample(turn, sound),
                SampleDo::ResumeOwn => self.set_playing_here(true),
                SampleDo::Say(words) => self.toast(words),
            }
        }
        self.show_samples();
    }

    /// A device taken for one player alone is not to be had by the other until it is given back.
    /// Without that there is nothing to wait for.
    fn sample_waits(&self) -> Duration {
        if cfg!(windows) && self.settings.borrow().exclusive { GONE } else { Duration::ZERO }
    }

    fn end_sample(&self) {
        let engine = self.sampling.engine.take();
        if let Some(engine) = engine { engine.end(self.sample_waits()); }
    }

    fn ask_for_sample(self: &Rc<Self>, turn: u64, call: nexus_core::nexus::asks::Call) {
        let answered = move |ctl: &Rc<Self>, answer| {
            let own_plays = ctl.playback.borrow().playing;
            let does = ctl.sampling.sampler.borrow_mut().answered(turn, answer, own_plays);
            ctl.do_samples(does);
        };
        let Some(connection) = crate::requests::current() else {
            return post(move |ctl| answered(ctl, Err(Trouble::NoAnswer)));
        };
        let context = connection.context;
        self.api_pool.spawn(move || {
            let answer = Client::new(context).hear(call);
            post(move |ctl| {
                // (Whoever has signed in since pressed nothing.)
                if crate::requests::current().is_some_and(|now| !now.context.same_session(context)) { return ctl.silence_samples(); }
                answered(ctl, answer);
            });
        });
    }

    fn play_sample(self: &Rc<Self>, turn: u64, sound: Sound) {
        let at = match sound {
            Sound::Clip(address) => Some(SoundAt::Clip(address)),
            Sound::Held(ticket) => crate::nexus::sound_address().map(|address| SoundAt::Held { address, ticket }),
        };
        let (Some(at), Some(client)) = (at, self.client()) else {
            return post(move |ctl| ctl.sample_over(turn, false));
        };
        // (Also if it was paused before this: it is held for a while after.)
        if !self.sample_waits().is_zero() { self.engine.let_go(self.sample_waits()); }
        // (With no sound card the player writes what it would have played: this one to a file beside.)
        let record_to = std::env::var_os("NEXUS_AUDIO_DUMP").map(|mut file| { file.push(".sample"); file.into() });
        #[cfg(test)]
        let record_to = record_to.or_else(|| Some(self.paths.buffers.join("sample.raw")));
        let engine = Engine::recording_to(self.paths.buffers.clone(), record_to, move |event| match event {
            Event::Finished => post(move |ctl| ctl.sample_over(turn, true)),
            Event::Failed { .. } | Event::NoDevice => post(move |ctl| ctl.sample_over(turn, false)),
            _ => {}
        });
        let pb = self.playback.borrow();
        let settings = self.settings.borrow();
        engine.set_output(&settings.output_device, false);
        engine.set_mono(settings.mono);
        engine.set_equalizer(settings.equalizer, settings.eq_gains, settings.eq_preamp_now());
        engine.set_volume(if pb.muted { 0.0 } else { pb.volume * pb.volume });
        engine.load(client, TrackRequest::sample(turn, at));
        engine.set_playing(true);
        drop((pb, settings));
        self.sampling.engine.replace(Some(engine));
    }

    /// The volume was moved: of what is heard, whichever that is.
    pub(crate) fn sample_volume(&self, volume: f32) {
        if let Some(engine) = &*self.sampling.engine.borrow() { engine.set_volume(volume); }
    }

    fn sample_over(self: &Rc<Self>, turn: u64, ended: bool) {
        let does = {
            let mut sampler = self.sampling.sampler.borrow_mut();
            if ended { sampler.ended(turn) } else { sampler.broke(turn) }
        };
        self.do_samples(does);
    }

    /// The buttons on screen, as things are.
    pub(super) fn show_samples(&self) {
        let view = self.ui.global::<ui::View>();
        view.set_samples_offered(self.samples_offered());
        let page = self.page.borrow();
        let held: Vec<ui::HeldFile> = page.held.iter().map(|file| ui::HeldFile {
            title: file.title.as_str().into(), words: file.words.as_str().into(), mark: number(self.sample_mark(&Sampled::Held(file.this.clone()))),
            deciding: self.deciding(file),
        }).collect();
        super::show_rows(&view.get_held(), &held, |rows| view.set_held(rows));
        let offers = view.get_offers();
        for (at, offer) in page.offers.iter().enumerate() {
            let Some(mut row) = offers.row_data(at) else { break };
            let (may, mark) = self.clip_of(offer);
            if (row.may_sample, row.sample) != (may, mark) {
                (row.may_sample, row.sample) = (may, mark);
                offers.set_row_data(at, row);
            }
        }
    }

    /// Whether thirty seconds of it can be heard, and whether they are.
    pub(super) fn clip_of(&self, offer: &crate::pages::OfferData) -> (bool, i32) {
        let Some(what) = clip(offer) else { return (false, 0) };
        let mark = self.sample_mark(&what);
        (mark != SampleMark::Quiet || self.clips_offered(), number(mark))
    }

    pub(super) fn press_clip_of(self: &Rc<Self>, at: usize) {
        let what = self.page.borrow().offers.get(at).and_then(clip);
        if let Some(what) = what { self.press_sample(what); }
    }
}

/// A song that isn't in the library.
fn clip(offer: &crate::pages::OfferData) -> Option<Sampled> {
    use nexus_core::nexus::asks::{Mark, What};
    match &offer.what {
        Some(What::Song(song)) if offer.mark != Mark::Here => Some(Sampled::Clip(song.clone())),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
