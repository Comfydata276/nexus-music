//! The Jam this app hosts, at the window: what the player did is told to the rules
//! (`crate::jam`), the changes they ask for are made to the queue on this thread, and the panel
//! shows how things stand. With a server that offers no Jams none of it is shown or reached.
//! What became of the Jams before is in [`past`].

mod past;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use nexus_core::nexus::jam::app::{Ending, Repeat, Why, WhyNot};
use nexus_core::nexus::jam::host::ends::Event;
use nexus_core::nexus::jam::host::{Ahead, Blocked, Current, Do, Mark, Measure, NotStarted, Queue, Ready, Seat, Steering};
use nexus_core::nexus::jam::limits::QUEUE_SHOWN;
use nexus_core::nexus::jam::ids::{Pixels, SongId};
use slint::{ComponentHandle, Image, Model, ModelRc, Rgb8Pixel, SharedPixelBuffer, VecModel};

use super::Controller;
use crate::jam::Shown;
use crate::playback::Playback;
use crate::ui;
use crate::ways::{What, Who};

/// The pieces of the panel: one at a time.
const SHARE: i32 = 0;

pub(crate) struct JamSide {
    seat: Cell<Seat>,
    /// The number of the queue the rules were last told of: another is another queue.
    queue: Cell<u64>,
    /// That queue has been chosen and has not sounded yet.
    changing: Cell<bool>,
    /// A change of the rules' own is being made: they are told of it at its end.
    editing: Cell<bool>,
    /// The question asked last about the Jam, by the number its window had.
    question: Cell<Option<i32>>,
    ticks: Cell<u32>,
    shown: RefCell<Shown>,
    account: Cell<Option<u64>>,
    people: Rc<VecModel<ui::JamPerson>>,
    picks: Rc<VecModel<ui::JamPick>>,
    past: past::Reading,
}

impl Default for JamSide {
    fn default() -> Self {
        Self {
            seat: Cell::default(), queue: Cell::default(), changing: Cell::default(), editing: Cell::default(), question: Cell::default(), ticks: Cell::default(),
            shown: RefCell::default(), account: Cell::default(), people: Rc::default(), picks: Rc::default(), past: Default::default(),
        }
    }
}

impl Controller {
    pub(crate) fn wire_jam(&self) {
        let jam = self.ui.global::<ui::Jam>();
        jam.set_people(ModelRc::from(self.jam.people.clone()));
        jam.set_picks(ModelRc::from(self.jam.picks.clone()));
        jam.on_set_keep_history(|on| { super::with(|ctl| ctl.keep_jams(on)); });
        jam.on_set_steer(|on| { super::with(|ctl| ctl.let_guests_steer(on)); });
        self.wire_past_jams();
        jam.on_opened(|| {
            super::with(|ctl| {
                ctl.forget_past_jams();
                ctl.jam_look();
            });
        });
        jam.on_start(|| { super::with(Controller::jam_start); });
        jam.on_choose_device(|| {
            super::with(|ctl| {
                ctl.ui.global::<ui::Linked>().set_open(true);
                crate::nexus::request_link_devices();
            });
        });
        jam.on_end(|| {
            super::with(|ctl| ctl.jam_question(
                "End this Jam?", "Everyone leaves it and the link stops working. Your music and your queue stay as they are.", "End Jam",
                |_| crate::jam::happened(Event::Pressed),
            ));
        });
        jam.on_replace(|| {
            super::with(|ctl| ctl.jam_question(
                "Replace the link?",
                "Everyone here now is sent out, and the old link stops working for good. Songs already asked for stay in your queue. Share the new link with the people you want back.",
                "Replace link",
                |ctl| {
                    crate::jam::replace_link();
                    ctl.ui.global::<ui::Jam>().set_pane(SHARE);
                },
            ));
        });
        jam.on_remove(|number| {
            if let Ok(number) = number.parse() {
                crate::jam::remove(number);
            }
        });
        jam.on_clear(|pick| {
            if let Some(pick) = SongId::from_hex(&pick) {
                crate::jam::clear(pick);
            }
        });
        jam.on_play_first(|pick| {
            let Some(pick) = SongId::from_hex(&pick) else { return };
            super::with(|ctl| match crate::jam::play(pick) {
                Some(what) => ctl.jam_do(what),
                None => ctl.toast("That song was taken back just now."),
            });
        });
    }

    // ----- What the app has of it ------------------------------------------------------------

    /// Who is signed in, and to a server that offers Jams or not. Looked at whenever the link
    /// looks at it.
    pub(crate) fn jam_account(&self, generation: Option<u64>) {
        self.jam_stands(generation, generation.is_some() && crate::link::one_host() && crate::nexus::jams_offered());
    }

    /// Whether the server keeps a history of the Jams the person signed in starts here. Their
    /// own choice: another's on this PC says nothing of it.
    fn keeps_jams(&self, settings: &crate::config::Settings) -> bool {
        !settings.jam_history_off.contains(&*self.folder.borrow())
    }

    pub(super) fn show_keeps_jams(&self, settings: &crate::config::Settings) {
        self.ui.global::<ui::Jam>().set_keep_history(self.keeps_jams(settings));
        self.ui.global::<ui::Jam>().set_steer(self.lets_guests_steer(settings));
    }

    /// Whether the guests of a Jam the person signed in starts here can steer it: their own
    /// choice, on until they make one (J6).
    fn lets_guests_steer(&self, settings: &crate::config::Settings) -> bool {
        !settings.jam_steer_off.contains(&*self.folder.borrow())
    }

    /// From Settings, the People tab or the Start notice: one setting. A Jam that is on follows
    /// it at once.
    fn let_guests_steer(&self, on: bool) {
        let who = self.folder.borrow().clone();
        if who.is_empty() {
            return;
        }
        self.change_setting(true, |settings| {
            if on { settings.jam_steer_off.remove(&who) } else { settings.jam_steer_off.insert(who) };
        });
        let on = self.lets_guests_steer(&self.settings.borrow());
        if crate::jam::is_on() {
            crate::jam::let_steer(on);
        }
    }

    fn keep_jams(&self, on: bool) {
        let who = self.folder.borrow().clone();
        if who.is_empty() {
            return;
        }
        self.change_setting(true, |settings| {
            if on { settings.jam_history_off.remove(&who) } else { settings.jam_history_off.insert(who) };
        });
    }

    fn jam_stands(&self, generation: Option<u64>, offered: bool) {
        let before = self.jam.account.replace(generation);
        let jam = self.ui.global::<ui::Jam>();
        self.show_keeps_jams(&self.settings.borrow());
        if jam.get_offered() != offered {
            jam.set_offered(offered);
            if !offered {
                jam.set_open(false);
            }
        }
        if before != generation || !offered {
            self.forget_past_jams();
        }
        if crate::jam::is_on() && (before != generation || !offered) {
            crate::jam::happened(match generation {
                None => Event::SignedOut,
                Some(_) if before != generation => Event::AccountChanged,
                Some(_) => Event::NotOffered,
            });
        }
    }

    pub(crate) fn jam_goes_offline(&self) {
        if crate::jam::is_on() {
            crate::jam::happened(Event::Offline);
            crate::jam::wait_until_said();
        }
    }

    /// Asked about the Jam that is on: if that ends by itself there is nothing left to answer.
    fn jam_question(&self, title: &str, message: &str, button: &str, action: impl FnOnce(&Rc<Self>) + 'static) {
        self.confirm_action(title, message, button, action);
        self.jam.question.set(Some(self.ui.global::<ui::Prompt>().get_revision()));
    }

    fn jam_question_is_over(&self) {
        let prompt = self.ui.global::<ui::Prompt>();
        if self.jam.question.take() == Some(prompt.get_revision()) && prompt.get_open() {
            self.dismiss_prompt();
        }
    }

    pub(crate) fn jam_seat(&self, seat: Seat) {
        if self.jam.seat.replace(seat) != seat {
            crate::jam::seated(seat);
        }
    }

    fn jam_blocked(&self) -> Option<Blocked> {
        Ready {
            offered: self.ui.global::<ui::Jam>().get_offered(),
            signed_in: self.jam.account.get().is_some() && self.client().is_some(),
            line: crate::jam::has_line() && crate::nexus::link_line_live(),
            offline: self.settings.borrow().offline,
            // A PC is in no car. One that plays is another device with the music.
            car: false,
            library: crate::search::current().is_some_and(|index| !index.library.songs.is_empty()),
            seat: self.jam.seat.get(),
        }.blocked()
    }

    /// What keeps a Jam from being started here just now, in the panel.
    fn jam_look(&self) {
        let blocked = self.jam_blocked();
        let jam = self.ui.global::<ui::Jam>();
        jam.set_blocked(blocked.map_or("", |why| blocked_words(why, crate::search::current().is_some())).into());
        jam.set_elsewhere(blocked == Some(Blocked::OtherDevice));
    }

    fn jam_start(self: &Rc<Self>) {
        if let Some(not) = self.guest_keeps_from_hosting() {
            return self.toast_note(not);
        }
        self.jam_look();
        if crate::jam::is_on() || self.jam_blocked().is_some() {
            return;
        }
        self.jam_begin();
    }

    fn jam_begin(&self) {
        self.ui.global::<ui::Jam>().set_trouble("".into());
        self.ui.global::<ui::Jam>().set_pane(SHARE);
        self.jam.queue.set(self.queue_number.get());
        self.jam.changing.set(false);
        let (keeps, steer) = {
            let settings = self.settings.borrow();
            (self.keeps_jams(&settings), self.lets_guests_steer(&settings))
        };
        crate::jam::start(self.jam_queue(), self.playback.borrow().playing, self.jam_measure(), self.jam.seat.get(), keeps, steer);
    }

    // ----- What the player did ---------------------------------------------------------------

    /// The queue as the rules know it: what plays; ahead of it, everything queued by hand and
    /// at least the stretch the guests are shown, then every request further on; and how many
    /// more follow. Each entry by its own number (J6).
    fn jam_queue(&self) -> Queue {
        self.stamp_queue();
        let pb = self.playback.borrow();
        let queued = pb.queued_ahead();
        let stretch = queued.max(QUEUE_SHOWN);
        let mut more = 0;
        let ahead = pb.order.iter().skip(pb.cursor + 1).enumerate()
            .filter_map(|(place, &entry)| Some((place, pb.queue.get(entry)?)))
            .filter(|(place, song)| {
                let wanted = *place < stretch || song.request != 0;
                more += u64::from(!wanted);
                wanted
            })
            .map(|(place, song)| Ahead {
                mark: song.request, entry: song.entry, id: song.id.clone(), title: song.title.clone(), artist: song.artist_label().to_owned(),
                queued: place < queued,
            }).collect();
        Queue {
            now: pb.current().map(|song| Current { turn: pb.turn, song: song.clone() }),
            ahead,
            more,
            newest: pb.newest(),
            shuffle: pb.shuffle,
            repeat: match pb.repeat { 1 => Repeat::All, 2 => Repeat::One, _ => Repeat::Off },
        }
    }

    /// The player or its queue is not as it was.
    pub(crate) fn jam_player(&self) {
        if !crate::jam::is_on() || self.jam.editing.get() {
            return;
        }
        let number = self.queue_number.get();
        let whole = self.jam.queue.replace(number) != number;
        let (wants, loading, next) = {
            let pb = self.playback.borrow();
            (pb.playing, pb.is_loaded(), pb.waits_for_more())
        };
        if whole {
            self.jam.changing.set(true);
        }
        if !wants || !loading {
            self.jam.changing.set(false);
        }
        crate::jam::player(self.jam_queue(), whole, wants, self.jam.changing.get() || next);
    }

    fn jam_measure(&self) -> Measure {
        let (position_ms, sounding) = self.jam_sound();
        Measure { position_ms, sounding, at: crate::jam::now() }
    }

    /// Four times a second, with the player's own clock.
    pub(crate) fn jam_tick(&self) {
        if !crate::jam::is_on() {
            let jam = self.ui.global::<ui::Jam>();
            if jam.get_offered() && jam.get_open() {
                self.jam_look();
            }
            return;
        }
        let measure = self.jam_measure();
        if measure.sounding && self.jam.changing.replace(false) {
            self.jam_player();
        }
        crate::jam::measured(measure);
        let ticks = self.jam.ticks.get().wrapping_add(1);
        self.jam.ticks.set(ticks);
        if ticks % 4 == 0 {
            self.jam_player();
            self.jam_show();
        }
    }

    // ----- What the rules ask for ------------------------------------------------------------

    pub(crate) fn jam_do(self: &Rc<Self>, what: Do) {
        match what {
            Do::Queue { edit, songs, next } => self.jam_edit(edit, |ctl| {
                if ctl.playback.borrow().current().is_none() {
                    return Err(WhyNot::Unavailable);
                }
                ctl.came_in(Who::Guest, What::Playing);
                ctl.guest_changes_next(|pb| pb.queue_up(songs.clone(), next));
                Ok(())
            }),
            Do::Steer { edit, steering } => self.jam_edit(edit, |ctl| ctl.jam_steer(steering)),
            Do::Take { edit, mark } => self.jam_edit(edit, |ctl| {
                if entry_ahead(&ctl.playback.borrow(), mark).is_none() {
                    return ctl.take_unbegun(mark).then_some(()).ok_or(WhyNot::Gone);
                }
                ctl.came_in(Who::Guest, What::Playing);
                ctl.guest_changes_next(|pb| if let Some(at) = entry_ahead(pb, mark) { pb.drop_at(at) });
                Ok(())
            }),
            Do::Begun => self.toast("That song has already begun."),
            // A guest's press is made only if the rules still say it may be, of the player as it is.
            Do::Play(_, Some(edit)) | Do::Jump(_, Some(edit), _) if !self.jam_may(edit) => {}
            Do::Play(song, edit) => {
                let refused = self.jam_cant_begin(edit, &song);
                self.play_before_what_is_paused(*song);
                self.jam_refuses(refused);
            }
            Do::Jump(mark, edit, before) => {
                let (at, ahead, cursor, on_it, playing) = {
                    let pb = self.playback.borrow();
                    let at = entry_ahead(&pb, mark);
                    let ahead = at.and_then(|at| pb.order.get(at)).and_then(|&entry| pb.queue.get(entry)).cloned();
                    (at, ahead, pb.cursor, pb.current().is_some_and(|song| song.request == mark), pb.playing)
                };
                let refused = ahead.as_ref().and_then(|song| self.jam_cant_begin(edit, song));
                match at {
                    // A Play while nothing plays: taken from its place and put before the song the
                    // player stands on, which then carries on where it was, as for one in no queue.
                    Some(at) if before && !playing => {
                        if let Some(song) = ahead {
                            if !self.cant_play_offline(&song) {
                                self.playback.borrow_mut().drop_at(at);
                            }
                            self.play_before_what_is_paused(song);
                        }
                    }
                    Some(at) => self.jump_to_upcoming(at - cursor - 1),
                    // The queue is on it already, and it was not begun.
                    None if on_it => self.set_playing(true),
                    None => self.toast("That song isn't in the queue any more."),
                }
                self.jam_refuses(refused);
            }
            Do::Over(why) => {
                self.jam_show();
                self.jam_question_is_over();
                if let Some(words) = over_words(why) {
                    self.toast_note(words);
                }
            }
            Do::NotStarted(why) => {
                self.jam_show();
                self.ui.global::<ui::Jam>().set_trouble(not_started_words(why).into());
            }
            Do::Incomplete => self.toast_note("Jam history incomplete. The Jam and your music go on."),
            Do::Unconfirmed => self.toast_note("Your server didn't answer in time. Check the Jam panel for how things stand, and try again if you need to."),
            // (Done away from the window.)
            Do::Search { .. } | Do::Cover { .. } => {}
        }
    }

    /// A guest's steering, made at the player as the person's own press would be, by the
    /// functions the presses themselves end in. The rules have checked it was meant for the
    /// queue as it is; an entry is found by its number, wherever it is now.
    fn jam_steer(self: &Rc<Self>, steering: Steering) -> Result<(), WhyNot> {
        let place = |entry: u64| self.playback.borrow().place_of(entry).ok_or(WhyNot::Gone);
        let _guest = self.begin_player_action(Who::Guest, true);
        match steering {
            Steering::Play => self.set_playing_here(true),
            Steering::Pause => self.set_playing_here(false),
            Steering::Skip => {
                // (Asked before it is made: said here either way, and answered as a Jump is.)
                let refused = self.next_is_refused();
                self.next_track_here();
                if refused {
                    return Err(WhyNot::Unavailable);
                }
            }
            Steering::Back => self.previous_track_here(),
            Steering::Seek { to_ms } => self.seek_here(to_ms as f64 / 1_000.0),
            Steering::Jump { entry } => {
                let at = place(entry)?;
                // As the host's own press on it: said here, and nothing moves. Answered as no more
                // to be tried: a guest's page repeats by itself what was only late (`Expired`), and
                // would begin the song as the server came back.
                if self.upcoming_refused_offline(at) {
                    return Err(WhyNot::Unavailable);
                }
                self.jump_to_upcoming_here(at);
            }
            Steering::Remove { entry } => self.remove_upcoming_here(place(entry)?),
            Steering::Move { entry, after } => {
                let from = place(entry)?;
                // After one queued by hand, or first, it is queued by hand; after one that is
                // not, it is not. Places are counted as they are with it taken out.
                let (to, queued) = match after {
                    None => (0, true),
                    Some(after) => {
                        let at = place(after)?;
                        let queued = at < self.playback.borrow().queued_ahead();
                        (if at < from { at + 1 } else { at }, queued)
                    }
                };
                self.move_upcoming_here(from, to, queued);
            }
            Steering::Clear { upto, also } => {
                // While nothing plays, a request the stopped queue stands on is named with the rest
                // that waited, and goes as a request not begun.
                let standing = {
                    let pb = self.playback.borrow();
                    let Some(current) = pb.current() else { return Err(WhyNot::Gone) };
                    (!pb.playing && current.entry != 0 && also.contains(&current.entry)).then_some(current.request)
                };
                self.came_in(Who::Guest, What::Playing);
                self.guest_changes_next(|pb| { pb.clear_upto(upto, &also); });
                if let Some(mark) = standing {
                    self.take_unbegun(mark);
                }
            }
            Steering::Shuffle(on) => self.link_shuffle(on),
            Steering::Repeat(mode) => self.link_repeat(match mode { Repeat::Off => 0, Repeat::All => 1, Repeat::One => 2 }),
        }
        Ok(())
    }

    /// Whether this edit may still be made, asked of the player as it is this moment: the rules
    /// are told first what it has done since (the host may have pressed something). If not, the
    /// rules are told so, and they answer as the line would have.
    fn jam_may(&self, edit: u64) -> bool {
        self.jam_player();
        match crate::jam::checks(edit) {
            Ok(()) => true,
            Err(why) => {
                crate::jam::edited(edit, Err(why), self.jam_queue());
                false
            }
        }
    }

    /// The guest's press that is to begin this song here, if the player will refuse it: the song
    /// isn't on this PC, and there is no server. Asked before the press is made, which says it. The
    /// host's own press (no edit) has nobody to answer, and one that goes to another of their
    /// devices is not refused here.
    fn jam_cant_begin(&self, edit: Option<u64>, song: &crate::subsonic::Song) -> Option<u64> {
        edit.filter(|_| !self.routes_clear_to_host() && self.cant_play_offline(song))
    }

    /// Answered at once, as no more to be tried, as a refused Skip or Jump is ([`Self::jam_steer`]):
    /// left to run out it is `Expired`, which a guest's page tries once more by itself.
    fn jam_refuses(&self, refused: Option<u64>) {
        if let Some(edit) = refused {
            crate::jam::edited(edit, Err(WhyNot::Unavailable), self.jam_queue());
        }
    }

    /// One change to the queue, if it is still to be made now, and what came of it.
    fn jam_edit(self: &Rc<Self>, edit: u64, make: impl FnOnce(&Rc<Self>) -> Result<(), WhyNot>) {
        // The rules see the player as it is now, before they are asked.
        self.jam_player();
        self.jam.editing.set(true);
        let did = crate::jam::checks(edit).and_then(|()| make(self));
        self.jam.editing.set(false);
        crate::jam::edited(edit, did, self.jam_queue());
        // A guest's play or pause: the rules know at once that the player now wants it so, or
        // the next press of either would be taken for one already made.
        self.jam_player();
    }

    /// The small picture of what plays.
    pub(crate) fn jam_cover(&self, song: SongId, art: String) {
        let Some(client) = self.client() else { return };
        let dir = self.covers.dir().to_owned();
        self.art_pool.spawn(move || {
            if let Some(pixels) = crate::covers::small(&client, &dir, &art) {
                crate::jam::pixels(song, Pixels::new(&pixels));
            }
        });
    }

    // ----- The panel -------------------------------------------------------------------------

    pub(crate) fn jam_show(&self) {
        let Some(now) = crate::jam::shown() else { return };
        let before = self.jam.shown.replace(now.clone());
        if before == now {
            return;
        }
        let jam = self.ui.global::<ui::Jam>();
        jam.set_on(now.on);
        jam.set_starting(now.starting);
        jam.set_away(now.away);
        jam.set_state(if now.changing { "Changing music…" } else if now.waiting { "Waiting for the first song" } else { "" }.into());
        jam.set_silent(now.waiting);
        let (name, mark) = apart(now.asked_for.as_deref().unwrap_or_default());
        (jam.set_asked_for(name.into()), jam.set_asked_for_mark(mark.into()));
        jam.set_ends(left_words(now.lasts_min, now.quiet_min).into());
        jam.set_here(now.people.iter().filter(|(_, _, here)| *here).count() as i32);
        if now.link != before.link {
            jam.set_copied(false);
            jam.set_link(now.link.clone().unwrap_or_default().into());
            jam.set_code(now.link.as_deref().and_then(code).unwrap_or_default());
        }
        let gone = now.people != before.people && same_rows(&self.jam.people, people_rows(&now.people));
        if now.picks != before.picks && same_rows(&self.jam.picks, pick_rows(&now.picks)) || gone {
            jam.set_gone(jam.get_gone().wrapping_add(1));
        }
        if !now.on && before.on {
            jam.set_pane(SHARE);
        }
        if now.on != before.on {
            self.past_jams_again();
        }
        self.jam_look();
    }

    /// Before the music is moved to another device by a choice made here: that ends the Jam.
    /// Says whether it asked, and does the move itself if the answer is yes.
    pub(crate) fn jam_asks_to_move(&self, name: &str, go: impl FnOnce(&Rc<Self>) + 'static) -> bool {
        if !crate::jam::is_on() {
            return false;
        }
        let to = if name.is_empty() { "another device" } else { name };
        self.jam_question(
            "Move the music?", &format!("Moving the music to {to} ends your Jam. Everyone leaves it and the link stops working."), "Move and end Jam", go,
        );
        true
    }
}

/// Where in the playing order the entry ahead with this mark is.
fn entry_ahead(pb: &Playback, mark: Mark) -> Option<usize> {
    (pb.cursor + 1..pb.order.len()).find(|&at| pb.order.get(at).and_then(|&entry| pb.queue.get(entry)).is_some_and(|song| song.request == mark))
}

fn people_rows(people: &[(u64, String, bool)]) -> Vec<ui::JamPerson> {
    people.iter().map(|(number, name, here)| {
        let (name, mark) = apart(name);
        ui::JamPerson { number: number.to_string().into(), name: name.into(), mark: mark.into(), here: *here }
    }).collect()
}

fn pick_rows(picks: &[crate::jam::Pick]) -> Vec<ui::JamPick> {
    picks.iter().map(|pick| {
        let (by, by_mark) = apart(&pick.by);
        ui::JamPick { pick: pick.pick.to_hex().into(), title: pick.title.as_str().into(), artist: pick.artist.as_str().into(), by: by.into(), by_mark: by_mark.into() }
    }).collect()
}

/// A name, and the number in brackets at its end, which is what tells two of one name apart.
fn apart(name: &str) -> (&str, &str) {
    let number = |mark: &str| mark.strip_suffix(')').is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()));
    match name.rfind(" (") {
        Some(at) if at > 0 && number(&name[at + 2..]) => (&name[..at], &name[at + 1..]),
        _ => (name, ""),
    }
}

/// Makes `model` read as `rows`, leaving those that are the same where they are: the keyboard
/// stays on the row it is on. Whether any went.
fn same_rows<T: PartialEq + Clone + 'static>(model: &VecModel<T>, rows: Vec<T>) -> bool {
    let (mut at, mut gone) = (0, false);
    for row in &rows {
        while model.row_data(at).is_some_and(|there| there != *row && !rows[at.min(rows.len())..].contains(&there)) {
            model.remove(at);
            gone = true;
        }
        if model.row_data(at).as_ref() != Some(row) {
            model.insert(at, row.clone());
        }
        at += 1;
    }
    gone |= model.row_count() > rows.len();
    while model.row_count() > rows.len() {
        model.remove(model.row_count() - 1);
    }
    gone
}

/// The link as a code to be read by a phone's camera, drawn here.
fn code(link: &str) -> Option<Image> {
    const CELL: usize = 8;
    /// The white edge every reader needs.
    const QUIET: usize = 4;
    let code = qrcode::QrCode::with_error_correction_level(link, qrcode::EcLevel::M).ok()?;
    let width = code.width();
    let dark = code.to_colors();
    let side = (width + 2 * QUIET) * CELL;
    let mut picture = SharedPixelBuffer::<Rgb8Pixel>::new(side as u32, side as u32);
    let white = Rgb8Pixel::new(255, 255, 255);
    for (at, pixel) in picture.make_mut_slice().iter_mut().enumerate() {
        let cell = |at: usize| (at / CELL).checked_sub(QUIET).filter(|at| *at < width);
        let is_dark = cell(at % side).zip(cell(at / side)).is_some_and(|(x, y)| dark[y * width + x] == qrcode::Color::Dark);
        *pixel = if is_dark { Rgb8Pixel::new(0, 0, 0) } else { white };
    }
    Some(Image::from_rgb8(picture))
}

/// `read`: there is a copy of the library here, whatever is in it.
fn blocked_words(why: Blocked, read: bool) -> &'static str {
    match why {
        Blocked::NotOffered => "Your server doesn't offer Jams.",
        Blocked::SignedOut => "Sign in to start a Jam.",
        Blocked::Offline => "Offline mode is on. A Jam needs your server.",
        Blocked::Car => "Music is playing in the car.",
        Blocked::NoLine => "Waiting for the connection to your server.",
        Blocked::NoLibrary if read => "Your library is empty, so there's nothing to search. Add music first, then start a Jam.",
        Blocked::NoLibrary => "Your library isn't ready to search yet. Give it a moment.",
        Blocked::OtherDevice => "The music is on another device. Bring it to this computer first, then start the Jam.",
    }
}

fn not_started_words(why: NotStarted) -> &'static str {
    match why {
        NotStarted::NoAnswer => "Your server didn't answer, so no Jam was started. Try again.",
        NotStarted::Refused(Why::Busy) => "Your server has as many Jams as it can hold. Try again later.",
        NotStarted::Over(Ending::OtherDevice) => "The music moved to another device, so no Jam was started.",
        NotStarted::Over(Ending::Ended | Ending::Left | Ending::SignedOut) => "",
        NotStarted::Over(_) => "No Jam was started. Try again.",
        NotStarted::Refused(_) => "Your server couldn't start a Jam just now. Try again.",
    }
}

/// Nothing is said of an end the host asked for.
fn over_words(why: Ending) -> Option<&'static str> {
    Some(match why {
        Ending::Ended | Ending::Left | Ending::SignedOut => return None,
        Ending::OtherDevice => "Your Jam has ended: the music moved to another device.",
        Ending::Car => "Your Jam has ended: the music moved to the car.",
        Ending::Quiet => "Your Jam has ended: nothing had played for 15 minutes.",
        Ending::TwelveHours => "Your Jam has ended after 12 hours. You can start another.",
        Ending::HostLost => "Your Jam has ended: the connection to your server was lost.",
        Ending::Erased => "Your Jam has ended: your listening history was deleted, and this Jam’s with it.",
        _ => "Your Jam has ended.",
    })
}

fn left_words(lasts: u64, quiet: Option<u64>) -> String {
    let minutes = |count: u64| if count == 1 { "1 minute".to_owned() } else { format!("{count} minutes") };
    match quiet {
        Some(left) => format!("Ends in {} if nothing plays.", minutes(left.max(1))),
        None if lasts <= 30 => format!("Ends in {}.", minutes(lasts.max(1))),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_that_stay_are_left_where_they_are() {
        let model = VecModel::from(vec![1, 2, 3, 4]);
        for rows in [vec![1, 3, 4], vec![1, 3, 5, 4], vec![5, 1], vec![], vec![2, 2, 7], vec![7, 2]] {
            same_rows(&model, rows.clone());
            assert_eq!(model.iter().collect::<Vec<_>>(), rows);
        }
    }

    /// Read back as a camera would: the three corners, and a white edge of four cells.
    #[test]
    fn the_code_is_drawn_whole_with_its_white_edge() {
        let picture = code(&format!("https://nexus.example.test/jam/{}", "a1".repeat(24))).expect("drawn");
        let pixels = picture.to_rgb8().expect("of plain colours");
        let side = pixels.width() as usize;
        assert_eq!(side, pixels.height() as usize);
        let dark = |x: usize, y: usize| pixels.as_slice()[(y * 8 + 4) * side + x * 8 + 4].r == 0;
        let cells = side / 8;
        assert!((0..cells).all(|at| (0..4).all(|edge| !dark(at, edge) && !dark(edge, at) && !dark(at, cells - 1 - edge) && !dark(cells - 1 - edge, at))));
        for (x, y) in [(4, 4), (cells - 11, 4), (4, cells - 11)] {
            assert!((0..7).all(|at| dark(x + at, y) && dark(x, y + at) && dark(x + 6, y + at) && dark(x + at, y + 6)), "a corner");
            assert!(!dark(x + 1, y + 1) && dark(x + 3, y + 3));
        }
    }

    /// An account begins with an empty library: that is no wait.
    #[test]
    fn an_empty_library_is_not_one_that_isnt_ready() {
        assert!(blocked_words(Blocked::NoLibrary, true).starts_with("Your library is empty"));
        assert!(blocked_words(Blocked::NoLibrary, false).ends_with("Give it a moment."));
    }

    #[test]
    fn what_is_left_is_said_only_when_it_matters() {
        assert_eq!(left_words(720, None), "");
        assert_eq!(left_words(30, None), "Ends in 30 minutes.");
        assert_eq!(left_words(700, Some(1)), "Ends in 1 minute if nothing plays.");
        assert_eq!(left_words(700, Some(15)), "Ends in 15 minutes if nothing plays.");
    }

    // ----- At the player ---------------------------------------------------------------------

    use crate::jam::stage::{self, LINE, pass};
    use crate::subsonic::Song;
    use nexus_core::nexus::jam::joined::aims::Asked;
    use nexus_core::nexus::jam::Upto;
    use nexus_core::nexus::jam::app::{
        self, AddSong, Apply, Change, FromHost, HostView, Mode, MoveTo, OnEntry, OnSong, Person, Playing, Prepared, RepeatTo, Search, SeekTo, Started, Switch, ToHost, Withdraw,
    };
    use nexus_core::nexus::jam::ids::{DraftId, Link, Proof, RunId};
    use nexus_core::nexus::jam::text::{Label, Query};

    fn song(id: &str) -> Song {
        Song { id: id.into(), title: format!("Title {id}"), artist: "Made up".into(), album: "Unseen".into(), duration: 200, ..Song::default() }
    }

    /// What plays and what comes, with a mark on what a guest asked for.
    fn order(ctl: &Controller) -> String {
        let pb = ctl.playback.borrow();
        pb.order.iter().skip(pb.cursor).map(|&entry| format!("{}{}", pb.queue[entry].id, if pb.queue[entry].request == 0 { "" } else { "*" })).collect::<Vec<_>>().join(" ")
    }

    /// The server's end of the line, of which one guest is told.
    struct Server<'a> {
        ctl: &'a Rc<Controller>,
        library: Vec<Song>,
        view: Option<HostView>,
        /// What was said of a history as the last Jam was started.
        record: Option<u64>,
        op: u64,
        link: Link,
        /// Everything the host sent, as it went on the line.
        heard: String,
    }

    fn run() -> RunId {
        RunId::from_bytes([9; 16])
    }

    impl Server<'_> {
        fn pass(&mut self, ms: u64) -> Vec<FromHost> {
            let said = pass(self.ctl, &self.library, ms);
            for word in &said {
                self.heard.push_str(&String::from_utf8_lossy(word.encode().expect("in form").bytes()));
                match word {
                    FromHost::Start(app::Start { view, record, .. }) => (self.view, self.record) = (Some(view.clone()), *record),
                    FromHost::Publish(app::Publish { view, .. }) | FromHost::Applied(app::Applied { view, .. })
                        | FromHost::Refused(app::Refused { view: Some(view), .. }) => self.view = Some(view.clone()),
                    _ => {}
                }
            }
            said
        }

        /// While music sounds here.
        fn starts(&mut self) {
            self.starts_in(Mode::Playing);
        }

        fn starts_in(&mut self, mode: Mode) {
            self.view = None;
            self.ctl.jam_begin();
            if mode == Mode::Playing {
                // (Nothing sounds in a test: it is said to.)
                crate::jam::measured(Measure { position_ms: 0, sounding: true, at: crate::jam::now() });
            }
            let said = self.pass(500);
            let Some(FromHost::Prepare(ask)) = said.iter().find(|word| matches!(word, FromHost::Prepare(_))) else { panic!("{said:?}") };
            crate::jam::heard(LINE, ToHost::Prepared(Prepared { ask: ask.ask, draft: DraftId::from_bytes([3; 16]), mode, within_ms: 10_000 }));
            let said = self.pass(1_000);
            let Some(FromHost::Start(start)) = said.iter().find(|word| matches!(word, FromHost::Start(_))) else { panic!("{said:?}") };
            crate::jam::heard(LINE, ToHost::Started(Started {
                ask: start.ask, run: run(), proof: Proof::from_bytes([4; 32]), grant: 1, generation: 1, link: self.link.clone(), lasts_ms: 43_200_000, quiet_ms: None,
            }));
            let people = Upto::new(vec![Person { participant: 1, name: Label::typed("Jo").unwrap(), here: true }]).unwrap();
            crate::jam::heard(LINE, ToHost::People(app::People { run: run(), n: 1, people }));
            self.pass(1_500);
            assert!(crate::jam::is_on());
        }

        fn asks(&mut self, change: Change) {
            let view = self.view.as_ref().expect("a state");
            self.op += 1;
            let mode = if view.state == Playing::Waiting { Mode::Waiting } else { Mode::Playing };
            crate::jam::heard(LINE, ToHost::Apply(Apply {
                run: run(), op: self.op, grant: 1, generation: 1, participant: 1, name: Label::typed("Jo").unwrap(), mode, change, revision: view.revision,
                clock: crate::jam::now(), since_ms: 0, within_ms: 5_000,
            }));
        }

        fn searches(&mut self, id: &str) -> Change {
            self.op += 1;
            crate::jam::heard(LINE, ToHost::Search(Search {
                run: run(), query: self.op, generation: 1, participant: 1, text: Query::typed(&format!("Title {id}")).unwrap(), within_ms: 2_000,
            }));
            let said = self.pass(1_300);
            let matches = said.iter().find_map(|word| if let FromHost::Matches(it) = word { Some(it) } else { None }).expect("an answer");
            Change::Add(AddSong { handle: matches.found.as_ref().expect("searched")[0].handle, query: self.op, library: matches.library, next: false })
        }

        fn adds(&mut self, id: &str) -> Result<SongId, WhyNot> {
            let change = self.searches(id);
            self.asks(change);
            self.answer()
        }

        fn answer(&mut self) -> Result<SongId, WhyNot> {
            let op = self.op;
            self.pass(1_500).iter().find_map(|word| match word {
                FromHost::Applied(it) if it.op == op => Some(Ok(it.pick.expect("an add is answered with its pick"))),
                FromHost::Refused(it) if it.op == op => Some(Err(it.why)),
                _ => None,
            }).expect("an answer")
        }

        /// A guest's steering, and what the host answered.
        fn steers(&mut self, change: Change) -> Result<(), WhyNot> {
            self.asks(change);
            self.answered()
        }

        /// What the host answered the last press, once the window has come to it.
        fn answered(&mut self) -> Result<(), WhyNot> {
            let op = self.op;
            self.pass(1_500).iter().find_map(|word| match word {
                FromHost::Applied(it) if it.op == op => Some(Ok(())),
                FromHost::Refused(it) if it.op == op => Some(Err(it.why)),
                _ => None,
            }).expect("an answer")
        }

        /// What the guests know the entry ahead with this song by.
        fn handle(&self, id: &str) -> SongId {
            let view = self.view.as_ref().expect("a state");
            view.queue.iter().find(|entry| entry.title.as_str() == format!("Title {id}")).map(|entry| entry.entry)
                .unwrap_or_else(|| panic!("{id} is not shown: {:?}", view.queue.iter().map(|entry| entry.title.as_str()).collect::<Vec<_>>()))
        }

        /// The song playing, as the guests are shown it.
        fn on(&self) -> OnSong {
            OnSong { song: self.view.as_ref().and_then(|view| view.now.as_ref()).map(|now| now.song) }
        }

        /// The titles of the requests the guests see, and which plays.
        fn board(&mut self) -> (Option<String>, Vec<String>) {
            self.ctl.jam_player();
            self.pass(1_500);
            let view = self.view.as_ref().unwrap();
            (view.now.as_ref().map(|now| now.title.as_str().to_owned()), view.picks.iter().map(|pick| pick.title.as_str().to_owned()).collect())
        }
    }

    /// C98: a page's test puts a library of its own in place of the app's. One that starts
    /// between the start of a Jam's test and its search waits for that test to end, and the
    /// search is answered from the library the Jam was started with.
    #[test]
    fn a_page_test_waits_for_a_jam_test_to_be_over() {
        use std::sync::mpsc::{RecvTimeoutError, channel};
        let event_loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-one-lock")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
        ctl.wire_jam();
        let stage = stage::set();
        ctl.jam_seat(Seat::Mine);
        ctl.play_songs(vec![song("A"), song("B")], 0, "", Asked::Song);
        let mut server = Server {
            ctl: &ctl, library: vec![song("A"), song("B"), song("D")], view: None, record: None, op: 0, heard: String::new(),
            link: Link::parse(&format!("https://nexus.example.test/jam/{}", "a1".repeat(24))).unwrap(),
        };
        server.starts();

        let (entered, waits) = channel();
        let page = std::thread::spawn(move || {
            // (Two: the first copy in a process may bear the number the Jam was given here.)
            for _ in 0..2 {
                let _turn = crate::controller::test_loop::apart();
                crate::asks::scene::library(&[]);
            }
            entered.send(()).unwrap();
        });
        let early = waits.recv_timeout(std::time::Duration::from_millis(500));
        server.adds("D").expect("the search is answered, and what it found is added");
        assert_eq!(early, Err(RecvTimeoutError::Timeout), "a page's test ran beside this one");

        drop((server, stage));
        ctl.release_test_window();
        drop((ctl, event_loop));
        page.join().unwrap();
        assert_eq!(waits.recv(), Ok(()));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The queue as the person knows it, whatever is done to it here, with a Jam on.
    #[test]
    fn what_a_guest_asks_for_goes_through_the_queue_as_any_song_does() {
        let _loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-player")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        // (Nothing answers there: the songs are loaded and make no sound.)
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
        ctl.wire_jam();
        let list = |ids: &[&str]| ids.iter().map(|id| song(id)).collect::<Vec<_>>();

        // With no line for Jams none of it does anything.
        ctl.play_songs(list(&["A", "B"]), 0, "", Asked::Song);
        ctl.jam_player();
        ctl.jam_tick();
        ctl.jam_show();
        crate::jam::happened(Event::Pressed);
        assert!(crate::jam::shown().is_none() && !crate::jam::is_on() && !crate::jam::has_line() && !ctl.jam_asks_to_move("Fern", |_| {}));
        assert_eq!(order(&ctl), "A B");

        let _stage = stage::set();
        ctl.jam_seat(Seat::Mine);
        let jam = ctl.ui.global::<ui::Jam>();
        let mut server = Server {
            ctl: &ctl, library: list(&["A", "B", "C", "D", "E", "F"]), view: None, record: None, op: 0, heard: String::new(),
            link: Link::parse(&format!("https://nexus.example.test/jam/{}", "a1".repeat(24))).unwrap(),
        };
        server.starts();
        assert!(jam.get_on() && jam.get_here() == 1 && jam.get_link().ends_with("a1a1") && jam.get_code().size().width > 100);
        assert_eq!(server.board(), (Some("Title A".into()), vec![]));

        // After what the person queued, and before the rest of the album.
        ctl.enqueue_here(list(&["C"]), false);
        let d = server.adds("D").expect("added");
        assert_eq!(order(&ctl), "A C D* B");
        assert_eq!(server.board(), (Some("Title A".into()), vec!["Title D".into()]));
        assert_eq!(jam.get_picks().row_data(0).map(|pick| (pick.title.to_string(), pick.by.to_string())), Some(("Title D".into(), "Jo".into())));
        assert_eq!(server.adds("D"), Err(WhyNot::AlreadyWaiting));

        // Another album: the person's own list is theirs, and the request goes along.
        ctl.play_songs(list(&["E", "F", "B"]), 0, "", Asked::Song);
        assert_eq!(order(&ctl), "E D* F B");
        ctl.set_shuffle(true);
        assert!(order(&ctl).starts_with("E D* "));
        assert_eq!((server.board(), jam.get_state().as_str()), ((None, vec!["Title D".into()]), "Changing music…"), "until it is heard");
        ctl.jam.changing.set(false);
        ctl.set_shuffle(false);
        assert_eq!(order(&ctl), "E D* F B");
        assert_eq!(server.board(), (Some("Title E".into()), vec!["Title D".into()]));

        // Its turn comes.
        ctl.next_track_here();
        assert_eq!(order(&ctl), "D* F B");
        assert_eq!(server.board(), (Some("Title D".into()), vec![]));
        assert_eq!(jam.get_asked_for(), "Jo");
        // The same song put in by hand, or begun again in a list, is the person's own.
        let was = ctl.playback.borrow().current().cloned().unwrap();
        assert_ne!(was.request, 0);
        ctl.enqueue_here(vec![was], false);
        assert_eq!(order(&ctl), "D* D F B");
        assert_eq!(server.board().1, Vec::<String>::new());

        // One taken back by who asked, and one cleared here.
        let c = server.adds("C").expect("added");
        assert_eq!(order(&ctl), "D* D C* F B");
        server.asks(Change::Withdraw(Withdraw { pick: c }));
        assert_eq!((server.answer(), order(&ctl).as_str()), (Ok(c), "D* D F B"));
        let c = server.adds("C").expect("added");
        jam.invoke_clear(c.to_hex().into());
        server.pass(1_500);
        assert_eq!(order(&ctl), "D* D F B");
        assert_eq!(jam.get_picks().row_count(), 0);

        // One the window comes to too late is not put in.
        let late = server.searches("A");
        server.asks(late);
        stage::later(5_001);
        assert_eq!((server.answer(), order(&ctl).as_str()), (Err(WhyNot::Expired), "D* D F B"));

        // The person puts on another album while one is on its way, and the window is busy with
        // just that: it goes along, once, and who asked is told that it was added.
        let b = server.searches("B");
        server.asks(b);
        ctl.play_songs(list(&["E", "F"]), 0, "", Asked::Song);
        let b = server.answer().expect("added");
        assert_eq!(order(&ctl), "E B* F");
        ctl.jam.changing.set(false);
        assert_eq!(server.board(), (Some("Title E".into()), vec!["Title B".into()]));

        // The queue is cleared by mistake, and guests go on asking: "Undo" is still there, and
        // brings back what was there with what they have asked for and taken back since.
        ctl.enqueue_here(list(&["G"]), false);
        assert_eq!(order(&ctl), "E B* G F");
        ctl.wire_playback();
        ctl.ui.global::<ui::Player>().invoke_clear_queue(false, false);
        assert_eq!(order(&ctl), "E B* G");
        server.adds("C").expect("added");
        server.asks(Change::Withdraw(Withdraw { pick: b }));
        assert_eq!((server.answer(), order(&ctl).as_str()), (Ok(b), "E G C*"));
        assert!(ctl.queue_undo_showing(), "taken away by a guest");
        ctl.undo_last();
        assert_eq!(order(&ctl), "E G C* F");
        let c = server.view.as_ref().unwrap().picks[0].pick;
        server.asks(Change::Withdraw(Withdraw { pick: c }));
        server.answer().expect("taken back");

        // Nothing plays: requests wait beside the empty player, and the first is played here.
        ctl.stop_playback();
        ctl.jam_seat(Seat::Nobody);
        assert_eq!(server.board(), (None, vec![]));
        assert!(jam.get_silent());
        let a = server.adds("A").expect("kept");
        let b = server.adds("B").expect("kept");
        assert_eq!((order(&ctl).as_str(), server.board().1.len()), ("", 2));
        jam.invoke_play_first(a.to_hex().into());
        ctl.jam_seat(Seat::Mine);
        assert_eq!(order(&ctl), "A* B*");
        ctl.jam.changing.set(false);
        assert_eq!(server.board(), (Some("Title A".into()), vec!["Title B".into()]));
        jam.invoke_play_first(d.to_hex().into());
        assert_eq!(order(&ctl), "A* B*", "one that waits no more");

        // It could not be begun after all: both wait, the one the player stands on too, and
        // each can be taken away.
        assert!(!ctl.take_unbegun(ctl.playback.borrow().current().unwrap().request), "not while it is to play");
        ctl.set_playing_here(false);
        ctl.jam_seat(Seat::Nobody);
        assert_eq!(server.board(), (None, vec!["Title A".into(), "Title B".into()]));
        server.asks(Change::Withdraw(Withdraw { pick: a }));
        assert_eq!((server.answer(), order(&ctl).as_str()), (Ok(a), "B*"));
        assert_eq!((server.board(), ctl.playback.borrow().playing), ((None, vec!["Title B".into()]), false));
        jam.invoke_clear(b.to_hex().into());
        server.pass(1_500);
        assert_eq!((order(&ctl).as_str(), server.board()), ("", (None, vec![])));
        let a = server.adds("A").expect("kept");
        server.adds("B").expect("kept");
        jam.invoke_play_first(a.to_hex().into());
        ctl.jam_seat(Seat::Mine);
        assert_eq!(order(&ctl), "A* B*");
        ctl.jam.changing.set(false);

        // A question still open when the Jam ends by itself goes with it, and any other stays.
        ctl.jam_stands(Some(1), true);
        jam.set_open(true);
        jam.invoke_replace();
        let prompt = ctl.ui.global::<ui::Prompt>();
        assert!(prompt.get_open() && jam.get_offered());
        // (The server no longer offers Jams.)
        ctl.jam_stands(Some(1), false);
        let said = server.pass(200);
        assert!(said.iter().any(|word| matches!(word, FromHost::End(_))), "{said:?}");
        assert!(!jam.get_offered() && !jam.get_open() && !jam.get_on() && !prompt.get_open() && !crate::jam::is_on());
        // (Another account signs in, to a server that does; then nobody.)
        for (generation, offered) in [(Some(2), true), (None, false)] {
            ctl.jam_stands(Some(1), true);
            server.starts();
            assert!(jam.get_on() && jam.get_offered());
            ctl.confirm_action("Something else?", "", "Yes", |_| {});
            ctl.jam_stands(generation, offered);
            let said = server.pass(200);
            assert!(said.iter().any(|word| matches!(word, FromHost::End(_))), "{said:?}");
            assert!(!jam.get_on() && jam.get_offered() == offered && prompt.get_open() && !crate::jam::is_on());
            ctl.dismiss_prompt();
        }
        assert_eq!((order(&ctl).as_str(), ctl.playback.borrow().playing), ("A* B*", true), "and the music goes on");

        // Started beside music that is paused: what is paused is not shown, the panel says what
        // guests see, and what is asked for is played before it, which is there afterwards.
        ctl.play_songs(list(&["D", "E", "F"]), 1, "", Asked::Song);
        ctl.enqueue_here(list(&["G"]), false);
        ctl.set_playing_here(false);
        ctl.jam_stands(Some(1), true);
        server.starts_in(Mode::Waiting);
        assert_eq!(server.board(), (None, vec![]));
        assert!(jam.get_silent() && jam.get_state() == "Waiting for the first song");
        let a = server.adds("A").expect("kept");
        server.adds("B").expect("kept");
        assert_eq!((order(&ctl).as_str(), server.board().1.len()), ("E G F", 2));
        jam.invoke_play_first(a.to_hex().into());
        assert_eq!(order(&ctl), "A* B* E G F");
        assert_eq!((server.board().0, jam.get_state().as_str()), (None, "Changing music…"), "until it is heard");
        assert!(!format!("{:?}", server.view).contains("Title E"), "{:?}", server.view);
        crate::jam::measured(Measure { position_ms: 0, sounding: true, at: crate::jam::now() });
        ctl.jam.changing.set(false);
        assert_eq!(server.board(), (Some("Title A".into()), vec!["Title B".into()]));
        // Once something is heard, the whole queue is shown (J6), what was paused included.
        server.board();
        let shown: Vec<_> = server.view.as_ref().unwrap().queue.iter().map(|entry| entry.title.as_str().to_owned()).collect();
        assert_eq!(shown, ["Title B", "Title E", "Title G", "Title F"]);
        // One more goes behind the others, still before what was paused.
        server.adds("C").expect("added");
        assert_eq!(order(&ctl), "A* B* C* E G F");
        for _ in 0..3 {
            ctl.next_track_here();
        }
        assert_eq!(order(&ctl), "E G F");
        ctl.jam.changing.set(false);
        assert_eq!((server.board(), jam.get_asked_for().as_str()), ((Some("Title E".into()), vec![]), ""), "the host's own again");

        // Shuffling and not shuffling leaves the rest to come, whatever its order.
        ctl.play_songs(list(&["D", "E", "F"]), 1, "", Asked::Song);
        ctl.set_playing_here(false);
        ctl.jam_seat(Seat::Nobody);
        let a = server.adds("A").expect("kept");
        server.adds("B").expect("kept");
        jam.invoke_play_first(a.to_hex().into());
        ctl.jam_seat(Seat::Mine);
        assert_eq!(order(&ctl), "A* B* E F");
        ctl.set_shuffle(true);
        assert!(order(&ctl).starts_with("A* B* ") && order(&ctl).len() == "A* B* D E F".len(), "{}", order(&ctl));
        ctl.set_shuffle(false);
        assert_eq!(order(&ctl), "A* B* E F");
        ctl.next_track_here();
        ctl.next_track_here();

        // The end leaves the music as it is.
        jam.invoke_end();
        assert!(crate::jam::is_on(), "asked first");
        ctl.prompt_confirmed("");
        let said = server.pass(200);
        assert!(matches!(said[..], [FromHost::End(_)]), "{said:?}");
        assert!(!jam.get_on() && jam.get_link().is_empty() && !crate::jam::is_on());
        assert_eq!((order(&ctl).as_str(), ctl.playback.borrow().playing), ("E F", true));
        ctl.play_songs(list(&["E"]), 0, "", Asked::Song);
        assert_eq!(order(&ctl), "E", "nobody's request any more");
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// J6: each of a guest's eleven steers is made on the player as the person's own press is, an
    /// entry found by its number wherever it is; "Guests can steer" off refuses them and leaves
    /// adding; and a song asked for to play next goes first. On e2eeed13 every steer, and an add
    /// to play next, was refused `not_allowed` at the player.
    #[test]
    fn a_guest_steers_the_queue_at_the_player() {
        let _loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-steer")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
        ctl.wire_jam();
        let _stage = stage::set();
        ctl.jam_seat(Seat::Mine);
        let jam = ctl.ui.global::<ui::Jam>();
        let list = |ids: &[&str]| ids.iter().map(|id| song(id)).collect::<Vec<_>>();
        ctl.play_songs(list(&["A", "B", "C", "D", "E", "F"]), 0, "", Asked::Song);
        let mut server = Server {
            ctl: &ctl, library: list(&["A", "B", "C", "D", "E", "F", "G"]), view: None, record: None, op: 0, heard: String::new(),
            link: Link::parse(&format!("https://nexus.example.test/jam/{}", "a1".repeat(24))).unwrap(),
        };
        assert!(jam.get_steer(), "on, until it is switched off");
        server.starts();
        server.board();
        let pb = |ctl: &Controller| {
            let pb = ctl.playback.borrow();
            (pb.playing, pb.position, pb.queued_ahead(), pb.shuffle, pb.repeat)
        };

        // The transport.
        assert_eq!(server.steers(Change::Pause(server.on())), Ok(()));
        assert!(!pb(&ctl).0);
        assert_eq!(server.steers(Change::Play(server.on())), Ok(()));
        assert!(pb(&ctl).0);
        let song = server.on().song.unwrap();
        assert_eq!(server.steers(Change::Seek(SeekTo { song, to_ms: 30_000 })), Ok(()));
        assert_eq!(pb(&ctl).1, 30.0);
        assert_eq!(server.steers(Change::Skip(server.on())), Ok(()));
        assert_eq!(order(&ctl), "B C D E F");
        server.board();
        assert_eq!(server.steers(Change::Back(server.on())), Ok(()));
        assert_eq!(order(&ctl), "A B C D E F");
        server.board();

        // The queue, by the entries' handles.
        assert_eq!(server.steers(Change::Remove(OnEntry { entry: server.handle("C") })), Ok(()));
        assert_eq!(order(&ctl), "A B D E F");
        assert_eq!(server.steers(Change::Move(MoveTo { entry: server.handle("F"), after: None })), Ok(()));
        assert_eq!((order(&ctl).as_str(), pb(&ctl).2), ("A F B D E", 1), "to play next, queued by hand");
        assert_eq!(server.steers(Change::Move(MoveTo { entry: server.handle("D"), after: Some(server.handle("F")) })), Ok(()));
        assert_eq!((order(&ctl).as_str(), pb(&ctl).2), ("A F D B E", 2), "after one queued by hand: queued by hand");
        assert_eq!(server.steers(Change::Move(MoveTo { entry: server.handle("F"), after: Some(server.handle("B")) })), Ok(()));
        assert_eq!((order(&ctl).as_str(), pb(&ctl).2), ("A D B F E", 1), "after one that is not: not");
        let b = server.handle("B");
        assert_eq!(server.steers(Change::Jump(OnEntry { entry: server.handle("E") })), Ok(()));
        assert_eq!(order(&ctl), "E D", "as the person's own jump: what was queued by hand stays next");
        server.board();
        assert_eq!(server.steers(Change::Remove(OnEntry { entry: b })), Err(WhyNot::Gone), "jumped over");

        // Clear: what was there when the guest pressed, the songs past the stretch too; what the
        // person queued after that stays.
        ctl.play_songs(list(&["A", "B", "C", "D", "E", "F", "G"]), 0, "", Asked::Song);
        ctl.jam.changing.set(false);
        server.board();
        ctl.enqueue_here(list(&["F"]), false);
        assert_eq!(order(&ctl), "A F B C D E F G");
        assert_eq!(server.steers(Change::Clear(Default::default())), Ok(()));
        assert_eq!(order(&ctl), "A F");

        // Shuffle and repeat.
        server.board();
        assert_eq!(server.steers(Change::Shuffle(Switch { on: true })), Ok(()));
        assert_eq!(server.steers(Change::Repeat(RepeatTo { mode: app::Repeat::All })), Ok(()));
        assert_eq!((pb(&ctl).3, pb(&ctl).4), (true, 1));
        server.board();
        assert_eq!(server.view.as_ref().map(|view| (view.shuffle, view.repeat)), Some((true, app::Repeat::All)));
        assert_eq!(server.steers(Change::Repeat(RepeatTo { mode: app::Repeat::One })), Ok(()));
        assert_eq!(server.steers(Change::Shuffle(Switch { on: false })), Ok(()));
        assert_eq!((pb(&ctl).3, pb(&ctl).4), (false, 2));

        // Switched off, here: no steering; adding goes on. Then a song to play next.
        jam.invoke_set_steer(false);
        assert!(!jam.get_steer() && ctl.settings.borrow().jam_steer_off.len() == 1);
        server.board();
        assert!(!server.view.as_ref().unwrap().steer);
        assert_eq!(server.steers(Change::Pause(server.on())), Err(WhyNot::NotAllowed));
        assert!(pb(&ctl).0);
        server.adds("C").expect("added");
        assert_eq!(order(&ctl), "A F C*");
        let next = match server.searches("D") { Change::Add(add) => Change::Add(AddSong { next: true, ..add }), _ => unreachable!() };
        assert_eq!(server.steers(next.clone()), Err(WhyNot::NotAllowed));
        jam.invoke_set_steer(true);
        assert!(jam.get_steer() && ctl.settings.borrow().jam_steer_off.is_empty());
        server.board();
        let next = match server.searches("D") { Change::Add(add) => Change::Add(AddSong { next: true, ..add }), _ => unreachable!() };
        assert_eq!(server.steers(next), Ok(()));
        assert_eq!(order(&ctl), "A D* F C*");
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// O1: "Guests can steer" off, at the player. Every verb a guest steers by, and a song to
    /// play next, is refused `not_allowed` and changes nothing in the queue or at the player:
    /// pressed while it is off (as a server that has not heard yet sends it on) while a song
    /// plays, while it is paused and while nothing plays; and switched off after the host took the
    /// press and before the window came to it. The test before this one pressed three of them.
    #[test]
    fn with_steering_off_no_guest_verb_is_made_at_the_player() {
        let _loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-steer-every")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
        ctl.wire_jam();
        let _stage = stage::set();
        ctl.jam_seat(Seat::Mine);
        let jam = ctl.ui.global::<ui::Jam>();
        let list = |ids: &[&str]| ids.iter().map(|id| song(id)).collect::<Vec<_>>();
        ctl.play_songs(list(&["A", "B", "C", "D", "E", "F"]), 0, "", Asked::Song);
        let mut server = Server {
            ctl: &ctl, library: list(&["A", "B", "C", "D", "E", "F", "G", "H", "I"]), view: None, record: None, op: 0, heard: String::new(),
            link: Link::parse(&format!("https://nexus.example.test/jam/{}", "a1".repeat(24))).unwrap(),
        };
        server.starts();
        server.board();
        let at = |ctl: &Controller| {
            let pb = ctl.playback.borrow();
            (order(ctl), pb.playing, pb.position, pb.queued_ahead(), pb.shuffle, pb.repeat)
        };
        // Steering or not, decided verb by verb with no wildcard arm: a change added to the wire
        // does not compile here until it is decided (and the library's steering_off tests fail
        // until it is pressed there).
        let steering = |change: &Change| match change {
            Change::Add(add) => add.next,
            Change::Withdraw(_) => false,
            Change::Play(_) | Change::Pause(_) | Change::Skip(_) | Change::Back(_) | Change::Seek(_) | Change::Jump(_) | Change::Remove(_)
                | Change::Move(_) | Change::Clear(_) | Change::Shuffle(_) | Change::Repeat(_) => true,
        };
        // One of each, against what is shown: `one` and `two` are entries shown ahead.
        let presses = |server: &mut Server, one: &str, two: &str| {
            let on = server.on();
            let (one, two) = (server.handle(one), server.handle(two));
            let next = match server.searches("I") { Change::Add(add) => Change::Add(AddSong { next: true, ..add }), _ => unreachable!() };
            let presses = vec![
                Change::Play(on.clone()),
                Change::Pause(on.clone()),
                Change::Skip(on.clone()),
                Change::Back(on.clone()),
                Change::Seek(SeekTo { song: on.song.unwrap_or(one), to_ms: 30_000 }),
                Change::Jump(OnEntry { entry: one }),
                Change::Remove(OnEntry { entry: one }),
                Change::Move(MoveTo { entry: two, after: None }),
                Change::Clear(Default::default()),
                Change::Shuffle(Switch { on: true }),
                Change::Repeat(RepeatTo { mode: app::Repeat::All }),
                next,
            ];
            assert!(presses.iter().all(|change| steering(change) && change.steers()));
            presses
        };
        let refused = |server: &mut Server, change: Change, when: &str| {
            let (before, said) = (at(server.ctl), format!("{change:?}"));
            assert_eq!(server.steers(change), Err(WhyNot::NotAllowed), "{when}: {said}");
            assert_eq!(at(server.ctl), before, "{when}: {said} changes nothing");
        };

        // Off, while a song plays and while it is paused.
        jam.invoke_set_steer(false);
        server.board();
        assert!(!server.view.as_ref().unwrap().steer);
        assert!(at(&ctl).1);
        for change in presses(&mut server, "E", "F") {
            refused(&mut server, change, "playing");
        }
        ctl.set_playing_here(false);
        server.board();
        assert!(server.on().song.is_some() && !at(&ctl).1, "paused, and still shown");
        for change in presses(&mut server, "E", "F") {
            refused(&mut server, change, "paused");
        }

        // Switched off after the host took the press, before the window comes to it. (A Play
        // while a song plays, and a Pause while it is paused, have nothing to make.)
        for (paused, skip) in [(false, 0), (true, 1)] {
            ctl.set_playing_here(!paused);
            server.board();
            for (place, change) in presses(&mut server, "E", "F").into_iter().enumerate().filter(|(place, _)| *place != skip) {
                jam.invoke_set_steer(true);
                server.board();
                let (before, said) = (at(&ctl), format!("{change:?}"));
                server.asks(change);
                jam.invoke_set_steer(false);
                assert_eq!(server.answered(), Err(WhyNot::NotAllowed), "on its way, paused {paused}: {place} {said}");
                assert_eq!(at(&ctl), before, "on its way, paused {paused}: {said} changes nothing");
            }
        }

        // Off while nothing plays, with G and H waiting; adding goes on.
        server.board();
        server.adds("G").expect("added");
        server.adds("H").expect("added");
        ctl.set_playing_here(false);
        ctl.jam_seat(Seat::Nobody);
        let (_, waiting) = server.board();
        assert_eq!((server.view.as_ref().unwrap().state, waiting), (Playing::Waiting, vec!["Title G".to_owned(), "Title H".to_owned()]));
        for change in presses(&mut server, "G", "H") {
            refused(&mut server, change, "waiting");
        }
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// J6, the lead's ruling 4 (16 Dec): while nothing plays, a request in the stopped queue is
    /// the Jam's: a guest takes it out, and a clear takes the one the queue stands on too, and
    /// nothing of the person's own goes with them.
    #[test]
    fn a_request_in_the_stopped_queue_is_taken_out_by_a_guest() {
        let _loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-stopped")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
        ctl.wire_jam();
        let _stage = stage::set();
        ctl.jam_seat(Seat::Mine);
        let list = |ids: &[&str]| ids.iter().map(|id| song(id)).collect::<Vec<_>>();
        ctl.play_songs(list(&["A", "B", "C"]), 0, "", Asked::Song);
        let mut server = Server {
            ctl: &ctl, library: list(&["A", "B", "C", "D", "E"]), view: None, record: None, op: 0, heard: String::new(),
            link: Link::parse(&format!("https://nexus.example.test/jam/{}", "a1".repeat(24))).unwrap(),
        };
        server.starts();
        server.board();
        server.adds("D").expect("added");
        server.adds("E").expect("added");
        assert_eq!(order(&ctl), "A D* E* B C");
        // To D, paused before a note of it is heard, and nobody plays.
        server.board();
        assert_eq!(server.steers(Change::Skip(server.on())), Ok(()));
        server.board();
        assert_eq!(server.steers(Change::Pause(server.on())), Ok(()));
        ctl.jam_seat(Seat::Nobody);
        let (_, waiting) = server.board();
        assert_eq!((server.view.as_ref().unwrap().state, waiting), (Playing::Waiting, vec!["Title D".to_owned(), "Title E".to_owned()]));
        assert_eq!(order(&ctl), "D* E* B C");
        assert_eq!(server.steers(Change::Remove(OnEntry { entry: server.handle("E") })), Ok(()));
        assert_eq!(order(&ctl), "D* B C", "E alone");
        server.board();
        assert_eq!(server.steers(Change::Clear(Default::default())), Ok(()));
        assert_eq!(order(&ctl), "B C", "the one it stood on, and nothing of the person's own");
        let (_, waiting) = server.board();
        assert!(waiting.is_empty(), "{waiting:?}");
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// J6 round 2, findings 1 and 2, at the window: the host presses Next after the line has
    /// taken a guest's Skip of A and before the window comes to it. The window asks again, of the
    /// player as it is: B is not skipped, and the guest is refused. The same for a guest's Play
    /// while nothing plays, with steering switched off between the line and the window.
    #[test]
    fn a_press_the_host_got_ahead_of_is_not_made_at_the_window() {
        let _loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-ahead")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
        ctl.wire_jam();
        let _stage = stage::set();
        ctl.jam_seat(Seat::Mine);
        let list = |ids: &[&str]| ids.iter().map(|id| song(id)).collect::<Vec<_>>();
        ctl.play_songs(list(&["A", "B", "C"]), 0, "", Asked::Song);
        let mut server = Server {
            ctl: &ctl, library: list(&["A", "B", "C", "D"]), view: None, record: None, op: 0, heard: String::new(),
            link: Link::parse(&format!("https://nexus.example.test/jam/{}", "a1".repeat(24))).unwrap(),
        };
        server.starts();
        server.board();
        server.asks(Change::Skip(server.on()));
        // The host's own Next, before the window has made the guest's.
        ctl.next_track_here();
        assert!(server.answered().is_err(), "refused");
        assert_eq!(order(&ctl), "B C", "B is not skipped");

        // Nothing plays, and a guest presses Play: switched off before the window begins it.
        ctl.set_playing_here(false);
        ctl.jam_seat(Seat::Nobody);
        server.adds("D").expect("kept");
        let (_, waiting) = server.board();
        assert_eq!((server.view.as_ref().unwrap().state, waiting), (Playing::Waiting, vec!["Title D".to_owned()]));
        server.asks(Change::Play(OnSong { song: None }));
        let jam = ctl.ui.global::<ui::Jam>();
        jam.invoke_set_steer(false);
        assert_eq!(server.answered(), Err(WhyNot::NotAllowed));
        assert_eq!(order(&ctl), "B C", "D is not begun");
        assert!(!ctl.playback.borrow().playing);
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// J6 round 2, finding 9: nothing plays, the host's A paused part way with Jo's request D
    /// after it in the stopped queue. A guest's Play begins D before A, and A carries on where it
    /// was once D is over. A guest's Jump to D goes to it, as a jump in the queue does.
    #[test]
    fn a_play_of_a_request_in_the_stopped_queue_leaves_the_paused_song_its_place() {
        let _loop = crate::controller::test_loop::take();
        let list = |ids: &[&str]| ids.iter().map(|id| song(id)).collect::<Vec<_>>();
        let at = |ctl: &Controller| (ctl.playback.borrow().current().map(|song| song.id.clone()).unwrap_or_default(), ctl.playback.borrow().position);
        for jump in [false, true] {
            let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new(if jump { "nexus-jam-stopped-jump" } else { "nexus-jam-stopped-play" })));
            let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
            ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
            ctl.wire_jam();
            let _stage = stage::set();
            let mut server = Server {
                ctl: &ctl, library: list(&["A", "B", "D"]), view: None, record: None, op: 0, heard: String::new(),
                link: Link::parse(&format!("https://nexus.example.test/jam/{}", "a1".repeat(24))).unwrap(),
            };
            ctl.jam_seat(Seat::Mine);
            ctl.play_songs(list(&["A", "B"]), 0, "", Asked::Song);
            server.starts();
            let d = server.adds("D").expect("added");
            assert_eq!(order(&ctl), "A D* B");
            ctl.seek_here(42.0);
            ctl.set_playing_here(false);
            ctl.jam_seat(Seat::Nobody);
            let (_, waiting) = server.board();
            assert_eq!((server.view.as_ref().unwrap().state, waiting), (Playing::Waiting, vec!["Title D".to_owned()]));
            let press = if jump { Change::Jump(OnEntry { entry: d }) } else { Change::Play(OnSong { song: None }) };
            server.asks(press);
            server.pass(300);
            if jump {
                assert_eq!((order(&ctl).as_str(), at(&ctl).0.as_str()), ("D* B", "D"), "a jump goes to it");
            } else {
                assert_eq!((order(&ctl).as_str(), at(&ctl)), ("D* A B", ("D".to_owned(), 0.0)));
                ctl.next_track_here();
                assert_eq!(at(&ctl), ("A".to_owned(), 42.0), "A where it was paused");
            }
            drop(server);
            ctl.release_test_window();
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// AT3: in a Jam, paused, with the music server away: a guest's Play on a queued song that
    /// isn't downloaded leaves the song in the queue and says it can't play offline.
    #[test]
    fn a_guests_play_while_paused_with_the_music_server_away_leaves_the_song_in_the_queue() {
        let _loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-stopped-away")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
        ctl.wire_jam();
        let _stage = stage::set();
        let list = |ids: &[&str]| ids.iter().map(|id| song(id)).collect::<Vec<_>>();
        let mut server = Server {
            ctl: &ctl, library: list(&["A", "B", "D"]), view: None, record: None, op: 0, heard: String::new(),
            link: Link::parse(&format!("https://nexus.example.test/jam/{}", "a1".repeat(24))).unwrap(),
        };
        ctl.jam_seat(Seat::Mine);
        ctl.play_songs(list(&["A", "B"]), 0, "", Asked::Song);
        server.starts();
        server.adds("D").expect("added");
        assert_eq!(order(&ctl), "A D* B");
        ctl.seek_here(42.0);
        ctl.set_playing_here(false);
        ctl.jam_seat(Seat::Nobody);
        let (_, waiting) = server.board();
        assert_eq!((server.view.as_ref().unwrap().state, waiting), (Playing::Waiting, vec!["Title D".to_owned()]));
        ctl.set_unreachable(true);
        let toast = ctl.ui.global::<ui::Toast>();
        toast.set_text("".into());
        server.asks(Change::Play(OnSong { song: None }));
        server.pass(300);
        assert_eq!(order(&ctl), "A D* B", "D stays in the queue when it can't play offline");
        assert!(!ctl.playback.borrow().playing);
        assert_eq!(toast.get_text(), "That isn't downloaded, so it can't play while you're offline");
        ctl.set_unreachable(false);
        drop(server);
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(dir);
    }

    const NOT_HERE: &str = "That isn't downloaded, so it can't play while you're offline";

    /// WIN-JAM-GUEST-PLAY-OFFLINE (A1's walk, 31 Dec): a Jam that has played, with the music
    /// server away or Offline mode on. A guest's "Play now" on a song to come that isn't on this
    /// PC does what the host's own press does: the PC says so, what plays or is paused stays as it
    /// was, the song keeps its place, and nothing begins by itself once the server is back. The
    /// guest is told that the song can't be played just now, which no page tries again by itself
    /// (`Expired` it would, for half a minute). On 4379aaec the PC left the paused song for the other.
    #[test]
    fn a_guests_play_now_on_a_song_that_is_not_here_offline_stops_nothing() {
        let _loop = crate::controller::test_loop::take();
        let list = |ids: &[&str]| ids.iter().map(|id| song(id)).collect::<Vec<_>>();
        for (by_choice, playing) in [(false, false), (false, true), (true, false), (true, true)] {
            let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-play-now-away")));
            let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
            ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
            ctl.wire_jam();
            let _stage = stage::set();
            let mut server = Server {
                ctl: &ctl, library: list(&["A", "B", "C", "D"]), view: None, record: None, op: 0, heard: String::new(),
                link: Link::parse(&format!("https://nexus.example.test/jam/{}", "a1".repeat(24))).unwrap(),
            };
            ctl.jam_seat(Seat::Mine);
            ctl.play_songs(list(&["A", "B", "C"]), 0, "", Asked::Song);
            server.starts();
            server.adds("D").expect("added");
            ctl.seek_here(42.0);
            if !playing {
                assert_eq!(server.steers(Change::Pause(server.on())), Ok(()));
            }
            assert_eq!(server.board(), (Some("Title A".into()), vec!["Title D".into()]));
            let toast = ctl.ui.global::<ui::Toast>();
            let away = |away: bool| {
                ctl.settings.borrow_mut().offline = by_choice && away;
                ctl.set_unreachable(!by_choice && away);
                toast.set_text("".into());
            };
            let stands = || {
                let on = {
                    let pb = ctl.playback.borrow();
                    (pb.current().map(|song| song.id.clone()), pb.current_token, pb.turn, pb.position, pb.playing)
                };
                (order(&ctl), on)
            };

            // The guest's own request, and a song of the host's.
            away(true);
            let before = stands();
            assert_eq!((before.0.as_str(), before.1.4), ("A D* B C", playing));
            for id in ["D", "B"] {
                toast.set_text("".into());
                let press = Change::Jump(OnEntry { entry: server.handle(id) });
                assert_eq!(server.steers(press), Err(WhyNot::Unavailable), "{id}, by choice: {by_choice}, playing: {playing}");
                assert_eq!((toast.get_text().as_str(), stands()), (NOT_HERE, before.clone()), "{id}, by choice: {by_choice}, playing: {playing}");
                assert!(!ctl.ui.global::<ui::Player>().get_reconnecting() && !ctl.waits_for_server());
            }
            assert_eq!(server.board(), (Some("Title A".into()), vec!["Title D".into()]), "the guests see it as it was");

            // The server is back: nothing begins by itself.
            away(false);
            ctl.resume_waiting();
            server.pass(1_500);
            assert_eq!(stands(), before);

            // Away again: a song that is here is gone to. And back: the one refused is too.
            ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: song("B"), file: "B.flac".into(), bytes: 5, at: 1 });
            away(true);
            let press = Change::Jump(OnEntry { entry: server.handle("B") });
            assert_eq!(server.steers(press), Ok(()), "by choice: {by_choice}, playing: {playing}");
            assert_eq!((stands().1.0.as_deref(), stands().1.4), (Some("B"), true));
            assert_eq!(toast.get_text(), "");
            server.board();
            away(false);
            let press = Change::Jump(OnEntry { entry: server.handle("D") });
            assert_eq!(server.steers(press), Ok(()), "by choice: {by_choice}, playing: {playing}");
            assert_eq!((stands().1.0.as_deref(), stands().1.4), (Some("D"), true));
            drop(server);
            ctl.release_test_window();
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// The same, for a guest's other presses that make the PC begin a song: Skip in a paused Jam
    /// with nothing to come that is here; and, before anything has played, Play and "Play now" on
    /// a request, which are the host's "Play first request". (These held on 4379aaec.)
    #[test]
    fn a_guests_skip_and_first_request_offline_stop_nothing() {
        let _loop = crate::controller::test_loop::take();
        let list = |ids: &[&str]| ids.iter().map(|id| song(id)).collect::<Vec<_>>();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-skip-away")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
        ctl.wire_jam();
        let _stage = stage::set();
        let mut server = Server {
            ctl: &ctl, library: list(&["A", "B", "D"]), view: None, record: None, op: 0, heard: String::new(),
            link: Link::parse(&format!("https://nexus.example.test/jam/{}", "a1".repeat(24))).unwrap(),
        };
        let toast = ctl.ui.global::<ui::Toast>();
        let on = || (ctl.playback.borrow().current().map(|song| song.id.clone()), ctl.playback.borrow().position, ctl.playback.borrow().playing);

        // Skip, paused.
        ctl.jam_seat(Seat::Mine);
        ctl.play_songs(list(&["A", "B"]), 0, "", Asked::Song);
        server.starts();
        server.adds("D").expect("added");
        ctl.seek_here(42.0);
        assert_eq!(server.steers(Change::Pause(server.on())), Ok(()));
        server.board();
        ctl.set_unreachable(true);
        toast.set_text("".into());
        assert_eq!(server.steers(Change::Skip(server.on())), Err(WhyNot::Unavailable));
        assert_eq!((toast.get_text().as_str(), order(&ctl).as_str(), on()), (NOT_HERE, "A D* B", (Some("A".to_owned()), 42.0, false)));
        ctl.set_unreachable(false);
        ctl.resume_waiting();
        server.pass(1_500);
        assert_eq!((order(&ctl).as_str(), on()), ("A D* B", (Some("A".to_owned()), 42.0, false)), "nothing begins by itself");

        // Nothing plays: the request waits in the stopped queue, and then in no queue.
        for queued in [true, false] {
            if !queued {
                ctl.stop_playback();
            }
            ctl.jam_seat(Seat::Nobody);
            if !queued && server.board().1.is_empty() {
                server.adds("D").expect("kept");
            }
            assert_eq!(server.board(), (None, vec!["Title D".into()]));
            ctl.set_unreachable(true);
            let before = (order(&ctl), on());
            let pick = server.view.as_ref().unwrap().picks[0].pick;
            for press in [Change::Play(OnSong { song: None }), Change::Jump(OnEntry { entry: pick })] {
                toast.set_text("".into());
                server.asks(press.clone());
                let op = server.op;
                let refused = server.pass(6_000).iter().any(|word| matches!(word, FromHost::Refused(it) if it.op == op && it.why == WhyNot::Unavailable));
                assert!(refused, "{press:?}, queued: {queued}");
                assert_eq!((toast.get_text().as_str(), (order(&ctl), on())), (NOT_HERE, before.clone()), "{press:?}, queued: {queued}");
            }
            ctl.set_unreachable(false);
            ctl.resume_waiting();
            assert_eq!(server.board(), (None, vec!["Title D".into()]), "it still waits");
            assert_eq!((order(&ctl), on()), before, "nothing begins by itself");
        }
        drop(server);
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// WIN-JAM-BEFORE-ON 2: a guest's Skip in a paused Jam, with the music server away and nothing
    /// else of the queue on this PC. Nothing moves here, and the guest is answered so. On c82afc58
    /// it was answered as done. A Skip that does something is done, as before: to a song that is
    /// here, or, while music plays, to the next one, which waits for the server.
    #[test]
    fn a_guests_skip_that_changes_nothing_is_answered_as_refused() {
        let _loop = crate::controller::test_loop::take();
        let list = |ids: &[&str]| ids.iter().map(|id| song(id)).collect::<Vec<_>>();
        for (playing, here, answered, stands) in [
            (false, false, Err(WhyNot::Unavailable), "A D* B"),
            (false, true, Ok(()), "B"),
            (true, false, Ok(()), "D* B"),
        ] {
            let how = format!("playing: {playing}, B is here: {here}");
            let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-skip-refused")));
            let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
            ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
            ctl.wire_jam();
            let _stage = stage::set();
            let mut server = Server {
                ctl: &ctl, library: list(&["A", "B", "D"]), view: None, record: None, op: 0, heard: String::new(),
                link: Link::parse(&format!("https://nexus.example.test/jam/{}", "a1".repeat(24))).unwrap(),
            };
            ctl.jam_seat(Seat::Mine);
            ctl.play_songs(list(&["A", "B"]), 0, "", Asked::Song);
            server.starts();
            server.adds("D").expect("added");
            ctl.seek_here(42.0);
            if !playing {
                assert_eq!(server.steers(Change::Pause(server.on())), Ok(()), "{how}");
            }
            server.board();
            if here {
                ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: song("B"), file: "B.flac".into(), bytes: 5, at: 1 });
            }
            ctl.set_unreachable(true);
            let toast = ctl.ui.global::<ui::Toast>();
            toast.set_text("".into());
            assert_eq!(server.steers(Change::Skip(server.on())), answered, "{how}");
            assert_eq!(order(&ctl), stands, "{how}");
            assert_eq!(ctl.waits_for_server(), playing, "{how}");
            if answered.is_err() {
                assert_eq!((toast.get_text().as_str(), ctl.playback.borrow().position, ctl.playback.borrow().playing), (NOT_HERE, 42.0, false), "{how}");
            }
            ctl.set_unreachable(false);
            drop(server);
            ctl.release_test_window();
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// WIN-JAM-BEFORE-ON 1: the host's "Play first request" with the music server away, beside a
    /// paused list. A request that is on this PC plays, and the list comes after it, from where it
    /// was paused, as with the server there; one that isn't is refused, and nothing moves. On
    /// c82afc58 the one that is here took the place of the whole list.
    #[test]
    fn play_first_request_with_the_music_server_away_keeps_the_paused_list() {
        let _loop = crate::controller::test_loop::take();
        let list = |ids: &[&str]| ids.iter().map(|id| song(id)).collect::<Vec<_>>();
        for (here, in_the_queue) in [(true, false), (true, true), (false, false), (false, true)] {
            let how = format!("the request is here: {here}, it waits in the paused queue: {in_the_queue}");
            let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-first-away")));
            let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
            ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
            ctl.wire_jam();
            let _stage = stage::set();
            let mut server = Server {
                ctl: &ctl, library: list(&["A", "D", "E", "F"]), view: None, record: None, op: 0, heard: String::new(),
                link: Link::parse(&format!("https://nexus.example.test/jam/{}", "a1".repeat(24))).unwrap(),
            };
            let on = || (ctl.playback.borrow().current().map(|song| song.id.clone()), ctl.playback.borrow().position, ctl.playback.borrow().playing);
            ctl.jam_seat(Seat::Mine);
            ctl.play_songs(list(&["D", "E", "F"]), 1, "", Asked::Song);
            let a = if in_the_queue {
                server.starts();
                let a = server.adds("A").expect("added");
                ctl.seek_here(42.0);
                ctl.set_playing_here(false);
                ctl.jam_seat(Seat::Nobody);
                a
            } else {
                ctl.seek_here(42.0);
                ctl.set_playing_here(false);
                ctl.jam_seat(Seat::Nobody);
                server.starts_in(Mode::Waiting);
                server.adds("A").expect("kept")
            };
            assert_eq!(server.board(), (None, vec!["Title A".into()]), "{how}");
            let paused = if in_the_queue { "E A* F" } else { "E F" };
            assert_eq!((order(&ctl).as_str(), on()), (paused, (Some("E".to_owned()), 42.0, false)), "{how}");
            // (E as well, so that the queue comes to it with the server away.)
            for id in ["E"].into_iter().chain(here.then_some("A")) {
                ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: song(id), file: format!("{id}.flac"), bytes: 5, at: 1 });
            }
            ctl.set_unreachable(true);
            let toast = ctl.ui.global::<ui::Toast>();
            toast.set_text("".into());
            ctl.ui.global::<ui::Jam>().invoke_play_first(a.to_hex().into());
            if here {
                assert_eq!((order(&ctl).as_str(), on()), ("A* E F", (Some("A".to_owned()), 0.0, true)), "{how}");
                ctl.next_track_here();
                assert_eq!((order(&ctl).as_str(), on()), ("E F", (Some("E".to_owned()), 42.0, true)), "{how}: the list from where it was");
            } else {
                assert_eq!((order(&ctl).as_str(), on()), (paused, (Some("E".to_owned()), 42.0, false)), "{how}");
                assert_eq!(toast.get_text(), NOT_HERE, "{how}");
                assert_eq!(server.board(), (None, vec!["Title A".into()]), "{how}: it still waits");
            }
            ctl.set_unreachable(false);
            drop(server);
            ctl.release_test_window();
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// WIN-FIRST-PLAY-ONCE: nothing plays, a guest's Play or "Play now" is to begin a request that
    /// isn't on this PC, and the music server is away. It is said here, nothing moves, and the
    /// guest is answered at once, as no more to be tried. On 0c3de856 the rules were not told: the
    /// press ran out after 4 s as `Expired`, which a guest's page tries once more by itself, so it
    /// was said here twice. With the request on this PC the same press begins it.
    #[test]
    fn a_guests_first_play_that_cant_begin_is_answered_at_once() {
        let _loop = crate::controller::test_loop::take();
        let list = |ids: &[&str]| ids.iter().map(|id| song(id)).collect::<Vec<_>>();
        for (jump, in_the_queue) in [(false, false), (false, true), (true, false), (true, true)] {
            let how = format!("Play now: {jump}, it waits in the paused queue: {in_the_queue}");
            let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-first-once")));
            let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
            ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
            ctl.wire_jam();
            let _stage = stage::set();
            let mut server = Server {
                ctl: &ctl, library: list(&["A", "D", "E", "F"]), view: None, record: None, op: 0, heard: String::new(),
                link: Link::parse(&format!("https://nexus.example.test/jam/{}", "a1".repeat(24))).unwrap(),
            };
            let on = || (ctl.playback.borrow().current().map(|song| song.id.clone()), ctl.playback.borrow().position, ctl.playback.borrow().playing);
            ctl.jam_seat(Seat::Mine);
            ctl.play_songs(list(&["D", "E", "F"]), 1, "", Asked::Song);
            let a = if in_the_queue {
                server.starts();
                let a = server.adds("A").expect("added");
                ctl.seek_here(42.0);
                ctl.set_playing_here(false);
                ctl.jam_seat(Seat::Nobody);
                a
            } else {
                ctl.seek_here(42.0);
                ctl.set_playing_here(false);
                ctl.jam_seat(Seat::Nobody);
                server.starts_in(Mode::Waiting);
                server.adds("A").expect("kept")
            };
            assert_eq!(server.board(), (None, vec!["Title A".into()]), "{how}");
            let paused = if in_the_queue { "E A* F" } else { "E F" };
            let press = if jump { Change::Jump(OnEntry { entry: a }) } else { Change::Play(OnSong { song: None }) };
            ctl.set_unreachable(true);
            let toast = ctl.ui.global::<ui::Toast>();
            // (The second is a press of its own: the first left nothing open.)
            for time in ["first", "second"] {
                toast.set_text("".into());
                server.asks(press.clone());
                let op = server.op;
                let refused = |said: &[FromHost]| said.iter().filter_map(|word| match word {
                    FromHost::Refused(it) if it.op == op => Some(it.why),
                    _ => None,
                }).collect::<Vec<_>>();
                let said = server.pass(1_000);
                assert_eq!(refused(&said), [WhyNot::Unavailable], "{how}, {time}: answered within a second");
                assert_eq!(toast.get_text(), NOT_HERE, "{how}, {time}");
                // Nothing more comes of it when its time would have run out.
                toast.set_text("".into());
                let said = server.pass(6_000);
                assert_eq!((refused(&said), toast.get_text().as_str()), (Vec::new(), ""), "{how}, {time}: once");
                assert_eq!((order(&ctl).as_str(), on()), (paused, (Some("E".to_owned()), 42.0, false)), "{how}, {time}");
            }
            assert_eq!(server.board(), (None, vec!["Title A".into()]), "{how}: it still waits");

            ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: song("A"), file: "A.flac".into(), bytes: 5, at: 1 });
            toast.set_text("".into());
            server.asks(press);
            let said = server.pass(1_000);
            assert!(!said.iter().any(|word| matches!(word, FromHost::Refused(_))), "{how}: {said:?}");
            assert_eq!(on(), (Some("A".to_owned()), 0.0, true), "{how}: it is here, and begins");
            assert_ne!(toast.get_text(), NOT_HERE, "{how}");
            ctl.set_unreachable(false);
            drop(server);
            ctl.release_test_window();
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// J6: "Guests can steer" switched off before a Jam is started holds from its first view.
    #[test]
    fn steering_off_at_start() {
        let _loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-steer-off")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
        ctl.wire_jam();
        let _stage = stage::set();
        ctl.jam_seat(Seat::Mine);
        let songs: Vec<_> = ["A", "B", "C"].iter().map(|id| song(id)).collect();
        ctl.play_songs(songs.clone(), 0, "", Asked::Song);
        let mut server = Server {
            ctl: &ctl, library: songs, view: None, record: None, op: 0, heard: String::new(), link: Link::parse(&format!("https://nexus.example.test/jam/{}", "a1".repeat(24))).unwrap(),
        };
        ctl.ui.global::<ui::Jam>().invoke_set_steer(false);
        server.starts();
        assert!(!server.view.as_ref().unwrap().steer);
        assert_eq!(server.steers(Change::Skip(server.on())), Err(WhyNot::NotAllowed));
        assert_eq!(order(&ctl), "A B C");
        drop(server);
        // The setting is the person's, and outlasts the app: off after a restart, and on again.
        let folder = ctl.folder.borrow().clone();
        ctl.release_test_window();
        drop(ctl);
        for on in [false, true] {
            let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
            assert_eq!(*ctl.folder.borrow(), folder);
            assert_eq!(ctl.lets_guests_steer(&ctl.settings.borrow()), on, "as it was left");
            ctl.let_guests_steer(true);
            ctl.release_test_window();
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The setting, as it stands when a Jam is started, and nothing after.
    #[test]
    fn a_history_is_asked_for_as_the_setting_stands_at_start() {
        let _loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-history")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
        ctl.wire_jam();
        let _stage = stage::set();
        ctl.jam_seat(Seat::Mine);
        let jam = ctl.ui.global::<ui::Jam>();
        let songs: Vec<_> = ["A", "B", "C"].iter().map(|id| song(id)).collect();
        ctl.play_songs(songs.clone(), 0, "", Asked::Song);
        let mut server = Server {
            ctl: &ctl, library: songs, view: None, record: None, op: 0, heard: String::new(), link: Link::parse(&format!("https://nexus.example.test/jam/{}", "a1".repeat(24))).unwrap(),
        };
        let notes = |said: &[FromHost]| said.iter().filter(|word| matches!(word, FromHost::Record(_)) || matches!(word, FromHost::End(end) if end.record.is_some())).count();
        assert!(ctl.keeps_jams(&ctl.settings.borrow()), "kept, unless it is switched off");
        for (at_start, after) in [(true, false), (false, true)] {
            jam.invoke_set_keep_history(at_start);
            server.starts();
            assert_eq!(server.record, at_start.then_some(nexus_core::nexus::jam::history::NOTICE));
            jam.invoke_set_keep_history(after);
            let mut noted = 0;
            for _ in 0..2 {
                ctl.next_track_here();
                ctl.jam_player();
                crate::jam::measured(Measure { position_ms: 0, sounding: true, at: crate::jam::now() });
                noted += notes(&server.pass(3_000));
            }
            jam.invoke_end();
            ctl.prompt_confirmed("");
            noted += notes(&server.pass(200));
            assert_eq!(noted > 0, at_start, "{noted}");
            assert!(!crate::jam::is_on());
            assert_eq!(ctl.keeps_jams(&ctl.settings.borrow()), after);
            ctl.play_songs(server.library.clone(), 0, "", Asked::Song);
        }
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// "Play first request" beside an album that is paused, pressed as people press.
    #[test]
    fn play_first_request_keeps_what_was_paused_whatever_else_is_on() {
        let _loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-paused")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        // (Nothing answers there: the songs are loaded and make no sound.)
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
        ctl.wire_jam();
        let list = |ids: &[&str]| ids.iter().map(|id| song(id)).collect::<Vec<_>>();
        let _stage = stage::set();
        ctl.jam_seat(Seat::Mine);
        let (jam, toast) = (ctl.ui.global::<ui::Jam>(), ctl.ui.global::<ui::Toast>());
        let mut server = Server {
            ctl: &ctl, library: list(&["A", "B", "C", "D", "E", "F"]), view: None, record: None, op: 0, heard: String::new(),
            link: Link::parse(&format!("https://nexus.example.test/jam/{}", "a1".repeat(24))).unwrap(),
        };
        let paused = |server: &mut Server<'_>, ids: &[&str], at: usize| {
            ctl.play_songs(list(ids), at, "", Asked::Song);
            ctl.set_playing_here(false);
            ctl.jam_seat(Seat::Nobody);
            server.starts_in(Mode::Waiting);
            let a = server.adds("A").expect("kept");
            server.adds("B").expect("kept");
            toast.set_text("".into());
            a
        };
        let over = |server: &mut Server<'_>| {
            crate::jam::happened(Event::Pressed);
            server.pass(200);
            ctl.jam.changing.set(false);
            assert!(!crate::jam::is_on());
        };

        // Pressed again, before it is heard and after: it is put on once, and no untruth is told.
        let a = paused(&mut server, &["D", "E", "F"], 1);
        jam.invoke_play_first(a.to_hex().into());
        assert_eq!(order(&ctl), "A* B* E F");
        for (heard, said) in [(false, ""), (true, "That song has already begun.")] {
            if heard {
                ctl.jam_seat(Seat::Mine);
                crate::jam::measured(Measure { position_ms: 0, sounding: true, at: crate::jam::now() });
                ctl.jam.changing.set(false);
            }
            assert_eq!(server.board().0.is_some(), heard);
            jam.invoke_play_first(a.to_hex().into());
            assert_eq!((order(&ctl).as_str(), ctl.playback.borrow().playing, toast.get_text().as_str()), ("A* B* E F", true, said));
        }
        over(&mut server);

        // Pressed as who asked for it takes it back: nothing is put on, and what is paused stays so.
        let a = paused(&mut server, &["D", "E", "F"], 1);
        server.asks(Change::Withdraw(Withdraw { pick: a }));
        server.answer().expect("taken back");
        jam.invoke_play_first(a.to_hex().into());
        assert_eq!((order(&ctl).as_str(), ctl.playback.borrow().playing), ("E F", false));
        assert_eq!(toast.get_text(), "That song was taken back just now.");
        over(&mut server);

        // One song paused, with nothing behind it.
        let a = paused(&mut server, &["D"], 0);
        jam.invoke_play_first(a.to_hex().into());
        assert_eq!(order(&ctl), "A* B* D");
        ctl.next_track_here();
        ctl.next_track_here();
        assert_eq!((order(&ctl).as_str(), ctl.playback.borrow().playing), ("D", true));
        over(&mut server);

        // Repeat stays as it was and loses nothing: the whole queue comes round again, with what
        // was asked for where it was put.
        for mode in [1, 2] {
            let a = paused(&mut server, &["D", "E", "F"], 1);
            ctl.set_repeat(mode);
            jam.invoke_play_first(a.to_hex().into());
            assert_eq!((order(&ctl).as_str(), ctl.playback.borrow().repeat), ("A* B* E F", mode));
            over(&mut server);
            for _ in 0..4 {
                ctl.next_track_here();
            }
            assert_eq!((order(&ctl).as_str(), ctl.playback.borrow().playing), ("D A* B* E F", true), "repeat {mode}");
            ctl.set_repeat(0);
        }

        // Shuffled before it was paused: the rest to come is the rest to come, and the list's own
        // order is there again afterwards.
        ctl.set_shuffle(true);
        let a = paused(&mut server, &["C", "D", "E", "F"], 1);
        let before = order(&ctl);
        assert!(before.starts_with("D ") && before.len() == "D C E F".len(), "{before}");
        jam.invoke_play_first(a.to_hex().into());
        assert_eq!(order(&ctl), format!("A* B* {before}"));
        ctl.next_track_here();
        ctl.next_track_here();
        assert_eq!(order(&ctl), before);
        ctl.set_shuffle(false);
        assert_eq!(order(&ctl), "D E F");
        over(&mut server);
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// H1 (J5 fault 6): the song paused when requests are put on before it carries on from where
    /// it was paused when the queue comes to it again, however it is come to; another copy of
    /// it starts as ever.
    #[test]
    fn a_paused_song_carries_on_where_it_was_after_the_requests() {
        let _loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-left")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
        ctl.wire_jam();
        let list = |ids: &[&str]| ids.iter().map(|id| song(id)).collect::<Vec<_>>();
        let _stage = stage::set();
        ctl.jam_seat(Seat::Mine);
        let jam = ctl.ui.global::<ui::Jam>();
        let mut server = Server {
            ctl: &ctl, library: list(&["A", "B", "D", "E", "F"]), view: None, record: None, op: 0, heard: String::new(),
            link: Link::parse(&format!("https://nexus.example.test/jam/{}", "a1".repeat(24))).unwrap(),
        };
        let at = |ctl: &Controller| (ctl.playback.borrow().current().map(|song| song.id.clone()).unwrap_or_default(), ctl.playback.borrow().position);
        let paused_at = |server: &mut Server<'_>, songs: Vec<Song>, on: usize, seconds: f64| {
            ctl.play_songs(songs, on, "", Asked::Song);
            ctl.seek_here(seconds);
            ctl.set_playing_here(false);
            ctl.jam_seat(Seat::Nobody);
            server.starts_in(Mode::Waiting);
            let a = server.adds("A").expect("kept");
            server.adds("B").expect("kept");
            jam.invoke_play_first(a.to_hex().into());
        };
        let over = |server: &mut Server<'_>| {
            crate::jam::happened(Event::Pressed);
            server.pass(200);
            ctl.jam.changing.set(false);
            assert!(!crate::jam::is_on());
        };

        // Come to by Next: from where it was paused, once; the second copy of it from its start.
        paused_at(&mut server, list(&["D", "E", "F", "E"]), 1, 42.0);
        assert_eq!((order(&ctl).as_str(), at(&ctl)), ("A* B* E F E", ("A".to_owned(), 0.0)));
        ctl.next_track_here();
        ctl.next_track_here();
        assert_eq!((order(&ctl).as_str(), at(&ctl)), ("E F E", ("E".to_owned(), 42.0)));
        ctl.next_track_here();
        ctl.next_track_here();
        assert_eq!(at(&ctl), ("E".to_owned(), 0.0), "another copy of it");
        over(&mut server);

        // Come to as the requests end by themselves: it is not run into from the end of the last
        // (from its start), it is started where it was.
        paused_at(&mut server, list(&["D", "E", "F"]), 1, 42.0);
        ctl.arm_next();
        assert!(ctl.playback.borrow().armed(), "A runs on into B");
        ctl.on_engine_event(crate::audio::engine::Event::Finished);
        assert_eq!(at(&ctl), ("B".to_owned(), 0.0));
        ctl.arm_next();
        assert!(!ctl.playback.borrow().armed(), "B does not run on into E from its start");
        ctl.on_engine_event(crate::audio::engine::Event::Finished);
        assert_eq!(at(&ctl), ("E".to_owned(), 42.0));
        over(&mut server);

        // Paused at its very start: from its start, as before.
        paused_at(&mut server, list(&["D", "E"]), 1, 0.0);
        ctl.next_track_here();
        ctl.next_track_here();
        assert_eq!(at(&ctl), ("E".to_owned(), 0.0));
        over(&mut server);
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// H2: a guest's Shuffle keeps what waits for its turn straight after what plays, in order
    /// and still waiting, and shuffles only the rest; off again, the list's own order is back.
    #[test]
    fn a_guests_shuffle_leaves_the_requests_next_and_waiting() {
        let _loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-shuffle")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
        ctl.wire_jam();
        let _stage = stage::set();
        ctl.jam_seat(Seat::Mine);
        let list = |ids: &[&str]| ids.iter().map(|id| song(id)).collect::<Vec<_>>();
        let all = ["A", "B", "C", "D", "E", "F", "G", "H"];
        ctl.play_songs(list(&all[..6]), 0, "", Asked::Song);
        let mut server = Server {
            ctl: &ctl, library: list(&all), view: None, record: None, op: 0, heard: String::new(),
            link: Link::parse(&format!("https://nexus.example.test/jam/{}", "a1".repeat(24))).unwrap(),
        };
        server.starts();
        server.board();
        server.adds("G").expect("added");
        server.adds("H").expect("added");
        assert_eq!(order(&ctl), "A G* H* B C D E F");
        for _ in 0..4 {
            server.board();
            assert_eq!(server.steers(Change::Shuffle(Switch { on: true })), Ok(()));
            let shuffled = order(&ctl);
            assert!(shuffled.starts_with("A G* H* ") && shuffled.len() == "A G* H* B C D E F".len(), "{shuffled}");
            let (_, waiting) = server.board();
            assert_eq!(waiting, ["Title G", "Title H"], "still waiting, in the order asked for");
            assert_eq!(server.steers(Change::Shuffle(Switch { on: false })), Ok(()));
            assert_eq!(order(&ctl), "A G* H* B C D E F");
        }
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_number_that_tells_two_of_one_name_apart_is_a_part_of_its_own() {
        for (name, parts) in [
            ("Wilhelmina Featherst (2)", ("Wilhelmina Featherst", "(2)")), ("Jo (2) (14)", ("Jo (2)", "(14)")), ("Jo", ("Jo", "")), ("Jo (two)", ("Jo (two)", "")),
            ("Jo ()", ("Jo ()", "")), (" (2)", (" (2)", "")), ("", ("", "")), ("Åsa 🎈 (3)", ("Åsa 🎈", "(3)")),
        ] {
            assert_eq!(apart(name), parts);
        }
    }

    // ----- In the window ---------------------------------------------------------------------

    /// What had the keyboard goes: the window has it back, and its shortcuts work unclicked.
    #[test]
    fn the_keyboard_comes_back_when_a_requests_row_goes() {
        use slint::platform::{Key, WindowEvent};
        let _loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-keys")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        let jam = ctl.ui.global::<ui::Jam>();
        ctl.wire_jam();
        let window = ctl.ui.window();
        window.set_size(slint::LogicalSize::new(1143.0, 746.0));
        ctl.ui.show().unwrap();
        ctl.ui.global::<ui::App>().set_signed_in(true);
        let (cleared, toggled) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let (clears, toggles) = (cleared.clone(), toggled.clone());
        jam.on_clear(move |_| clears.set(clears.get() + 1));
        ctl.ui.global::<ui::Player>().on_toggle(move || toggles.set(toggles.get() + 1));
        let settle = || {
            window.take_snapshot().unwrap();
            slint::platform::update_timers_and_animations();
        };
        let key = |text: slint::SharedString| {
            window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            window.dispatch_event(WindowEvent::KeyReleased { text });
            settle();
        };
        let pick = |at: u8| crate::jam::Pick { pick: SongId::from_bytes([at; 16]), title: format!("Glass Lantern {at}"), artist: "Juniper Static".into(), by: "Jo".into() };
        let show = |picks: &[crate::jam::Pick]| {
            if same_rows(&ctl.jam.picks, pick_rows(picks)) {
                jam.set_gone(jam.get_gone() + 1);
            }
            settle();
        };
        (jam.set_offered(true), jam.set_on(true), jam.set_open(true), jam.set_pane(2));
        // The keyboard on the cross of the first request: past Past Jams, End and the three pieces.
        let to_a_cross = || {
            jam.set_open(true);
            show(&[pick(1), pick(2)]);
            ctl.ui.global::<ui::App>().set_main_focus(ctl.ui.global::<ui::App>().get_main_focus() + 1);
            settle();
            let tabs = (0..200).find(|_| { key(Key::Tab.into()); jam.get_has_keys() });
            assert!(tabs.is_some(), "the panel is never come to");
            (0..5).for_each(|_| key(Key::Tab.into()));
            let before = cleared.get();
            key(Key::Return.into());
            assert_eq!(cleared.get(), before + 1, "on a cross");
        };
        let works = |what: &str| {
            let before = toggled.get();
            key(" ".into());
            assert_eq!(toggled.get(), before + 1, "Space, {what}");
            key(Key::Escape.into());
            assert!(!jam.get_open(), "Escape, {what}");
        };
        to_a_cross();
        show(&[pick(2)]);
        works("after it was cleared here, or taken back by its guest");
        // One goes and another comes in the same moment.
        to_a_cross();
        show(&[pick(2), pick(3)]);
        works("after its row was another's");
        to_a_cross();
        key(Key::Escape.into());
        assert!(!jam.get_open());
        works("after Escape on the cross");
        // And a row that stays keeps it.
        to_a_cross();
        show(&[pick(1), pick(2), pick(3)]);
        let before = cleared.get();
        key(" ".into());
        assert_eq!(cleared.get(), before + 1);
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Connect has a way in at its foot, always in sight and come to by the keyboard, only where
    /// Jams are offered. Where they are not it has the same rows in the same places, and the
    /// same stops for the keyboard, whatever is known of a Jam.
    #[test]
    fn connect_has_a_way_in_only_where_jams_are_offered() {
        use slint::platform::{Key, WindowEvent};
        let _loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-connect")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        let (jam, linked) = (ctl.ui.global::<ui::Jam>(), ctl.ui.global::<ui::Linked>());
        ctl.wire_jam();
        let window = ctl.ui.window();
        ctl.ui.show().unwrap();
        ctl.ui.global::<ui::App>().set_signed_in(true);
        (linked.set_one_host(true), linked.set_host_here(true));
        let device = |name: &str| ui::HostDevice { place: name.into(), name: name.into(), about: "".into(), phone: false, tappable: true, moving: false, update: "".into() };
        let devices = |names: &[&str]| slint::ModelRc::new(VecModel::from(names.iter().map(|name| device(name)).collect::<Vec<_>>()));
        let drawn = |name: &str| {
            // (Opened anew: not scrolled to where the keyboard was.)
            linked.set_open(false);
            window.take_snapshot().unwrap();
            linked.set_open(true);
            ctl.ui.global::<ui::App>().set_main_focus(ctl.ui.global::<ui::App>().get_main_focus() + 1);
            window.take_snapshot().unwrap();
            slint::platform::update_timers_and_animations();
            let picture = window.take_snapshot().unwrap();
            if let Ok(folder) = std::env::var("NEXUS_TEST_SHOTS") {
                let size = (picture.width(), picture.height());
                image::save_buffer(format!("{folder}/{name}-{}x{}.png", size.0, size.1), picture.as_bytes(), size.0, size.1, image::ColorType::Rgba8).unwrap();
            }
            picture
        };
        // What is drawn at each stop, so many of them: the ring is in another place each time.
        let stops = || {
            drawn("connect-again");
            (0..60).map(|_| {
                window.dispatch_event(WindowEvent::KeyPressed { text: Key::Tab.into() });
                window.dispatch_event(WindowEvent::KeyReleased { text: Key::Tab.into() });
                window.take_snapshot().unwrap().as_bytes().to_vec()
            }).collect::<Vec<_>>()
        };
        let away = ["Attic Tablet", "Hall Speaker", "Landing Radio", "Garden Shed", "Boat Cabin", "Spare Laptop", "Workshop Bench", "Laundry Radio"];
        for (width, height) in [(820.0, 560.0), (1143.0, 746.0)] {
            window.set_size(slint::LogicalSize::new(width, height));
            for (name, here, gone) in [("few", &["Kitchen"][..], &[][..]), ("many", &["Kitchen", "Porch"][..], &away[..])] {
                (linked.set_play_on(devices(here)), linked.set_not_here(devices(gone)));
                (jam.set_offered(false), jam.set_on(false), jam.set_open(false), jam.set_here(0), jam.set_away(false), linked.set_open(true));
                let (before, tabs) = (drawn(&format!("connect-{name}-none")), stops());
                (jam.set_on(true), jam.set_open(true), jam.set_here(3), jam.set_away(true), jam.set_link("https://nexus.example.test/jam/a1".into()));
                assert!(drawn("connect-again").as_bytes() == before.as_bytes() && stops() == tabs, "{name}, {width}: another Connect, and none is offered");

                (jam.set_on(false), jam.set_open(false), jam.set_here(0), jam.set_away(false), jam.set_offered(true));
                let offered = drawn(&format!("connect-{name}-offered"));
                // The panel is 308 wide at the right. All that is new in it is in its last 66.
                let (wide, high) = (offered.width() as usize, offered.height() as usize);
                let changed = (0..high).filter(|y| (wide - 300..wide - 8).any(|x| offered.as_slice()[y * wide + x] != before.as_slice()[y * wide + x])).collect::<Vec<_>>();
                assert!(!changed.is_empty(), "{name}, {width}: no way in");
                if name == "few" {
                    assert!(changed.last().unwrap() - changed[0] <= 66, "{width}: rows {}..{} changed", changed[0], changed.last().unwrap());
                }
                (jam.set_on(true), jam.set_here(2));
                assert!(drawn(&format!("connect-{name}-on")).as_bytes() != offered.as_bytes());
                (jam.set_on(false), jam.set_here(0));
            }
            // Come to by the keyboard, and pressed: the panel of Jams in place of Connect.
            let opened = Rc::new(Cell::new(0));
            let opens = opened.clone();
            jam.on_opened(move || opens.set(opens.get() + 1));
            let press = |text: slint::SharedString| {
                window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                window.dispatch_event(WindowEvent::KeyReleased { text });
            };
            let stop = {
                (linked.set_play_on(devices(&["Kitchen"])), linked.set_not_here(devices(&[])));
                drawn("connect-again");
                let rows = window.take_snapshot().unwrap();
                let (wide, high) = (rows.width() as usize, rows.height() as usize);
                (1..60).find(|_| {
                    press(Key::Tab.into());
                    let now = window.take_snapshot().unwrap();
                    (high - 140..high - 110).all(|y| now.as_slice()[y * wide + wide - 24] != rows.as_slice()[y * wide + wide - 24])
                })
            };
            let come = stop.is_some() && { press(Key::Return.into()); opened.get() == 1 };
            assert!(come && jam.get_open() && !linked.get_open(), "{width}: the way in is never come to");
        }
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// With a server that offers none, nothing of Jams can be drawn, whatever else is set; and
    /// with one that does, each piece of the panel is drawn at the sizes a laptop has.
    #[test]
    fn nothing_of_it_is_drawn_unless_it_is_offered() {
        use slint::platform::{PointerEventButton, WindowEvent};
        let _loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-window")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        let jam = ctl.ui.global::<ui::Jam>();
        ctl.wire_jam();
        let window = ctl.ui.window();
        window.set_size(slint::LogicalSize::new(1143.0, 746.0));
        ctl.ui.show().unwrap();
        ctl.ui.global::<ui::App>().set_signed_in(true);
        let drawn = |name: &str| {
            let picture = window.take_snapshot().unwrap();
            if let Ok(folder) = std::env::var("NEXUS_TEST_SHOTS") {
                let size = (picture.width(), picture.height());
                image::save_buffer(format!("{folder}/{name}-{}x{}.png", size.0, size.1), picture.as_bytes(), size.0, size.1, image::ColorType::Rgba8).unwrap();
            }
            picture.as_bytes().to_vec()
        };
        let before = drawn("none");
        jam.set_open(true);
        jam.set_pane(1);
        jam.set_blocked("Sign in to start a Jam.".into());
        jam.set_elsewhere(true);
        assert!(drawn("none-again") == before);
        (jam.set_on(true), jam.set_here(3), jam.set_link("https://nexus.example.test/jam/a1".into()), jam.set_away(true));
        assert!(drawn("none-still") == before);
        (jam.set_on(false), jam.set_here(0), jam.set_away(false), jam.set_past(1));
        assert!(drawn("none-past") == before);
        (jam.set_past(0), jam.set_offered(true));
        assert!(drawn("start-elsewhere") != before);
        jam.set_trouble("Your server didn't answer, so no Jam was started. Try again.".into());
        assert!(drawn("start-trouble") != before);
        (jam.set_trouble("".into()), jam.set_elsewhere(false), jam.set_blocked("".into()), jam.set_pane(0));

        let long = "The Long Road Home Through the Valley of Small Hours and Other Unfinished Business (Live at the Old Boathouse)";
        let person = |number: u64, name: &str, here| (number, name.to_owned(), here);
        let link = format!("https://nexus.example.test/jam/{}", "a1".repeat(24));
        let people = vec![person(1, "Jo (1)", true), person(2, "Wilhelmina Featherstoneh", true), person(3, "Wilhelmina Featherst (2)", false)];
        let picks = (1..=12u8).map(|at| crate::jam::Pick {
            pick: SongId::from_bytes([at; 16]), title: if at % 3 == 0 { long.into() } else { format!("Glass Lantern {at}") },
            artist: if at % 2 == 0 { "The Extraordinarily Long Winded Ensemble of Upper Marrow Lane".into() } else { "Juniper Static".into() }, by: people[usize::from(at) % 3].1.clone(),
        }).collect::<Vec<_>>();
        for (width, height) in [(820.0, 560.0), (1143.0, 746.0)] {
            window.set_size(slint::LogicalSize::new(width, height));
            jam.set_on(false);
            // What is kept is said both ways before Start; and what was, beside a Jam or not.
            jam.set_keep_history(false);
            let mut seen = vec![drawn("start-not-kept")];
            jam.set_keep_history(true);
            seen.push(drawn("start"));
            jam.set_past(1);
            seen.push(drawn("past-none"));
            ctl.jam.past.jams.set_vec((0..9).map(|at| ui::PastJam {
                jam: format!("{at:032x}").into(), when: format!("Sat {} Dec, 9:24 pm", 20 - at).into(),
                about: if at == 0 { "On now · 2 people · 3 requests" } else { "Incomplete · 3 hr 12 min · 12 people · 48 requests" }.into(), on: at == 0,
            }).collect::<Vec<_>>());
            seen.push(drawn("past"));
            (jam.set_past(2), jam.set_past_title("Sat 20 Dec, 9:24 pm".into()), jam.set_past_about("3 hr 12 min · 2 people · 3 requests".into()));
            let line = |kind, first: &str, second: &str| ui::PastLine { kind, first: first.into(), second: second.into() };
            let (person, event) = (|name: &str, when: &str| line(1, name, when), |when: &str, words: &str| line(2, when, words));
            ctl.jam.past.lines.set_vec(vec![line(0, "People", ""), person("Jo (1)", "9:24 pm to 11:40 pm, there at the end"), person("Wilhelmina Featherstoneh", "9:31 pm to 9:58 pm, sent out by a new link"), line(0, "What was done", ""), event("9:25 pm", "Jo (1) asked for “Glass Lantern” by Juniper Static"), event("10:07 pm", &format!("Played “{long}” by Juniper Static, asked for by Wilhelmina Featherstoneh"))]);
            seen.push(drawn("past-one"));
            (jam.set_past_trouble("Your server didn’t answer. Try again.".into()), jam.set_past_again(true));
            seen.push(drawn("past-trouble"));
            ctl.jam.past.lines.set_vec(vec![]);
            (jam.set_past_trouble("".into()), jam.set_past_again(false), jam.set_past_gone(true));
            seen.push(drawn("past-gone"));
            ctl.forget_past_jams();
            assert_eq!(jam.get_past_jams().row_count() + jam.get_past_lines().row_count(), 0);
            (jam.set_on(true), jam.set_here(2), jam.set_link(link.as_str().into()), jam.set_code(code(&link).unwrap()));
            same_rows(&ctl.jam.people, people_rows(&people));
            same_rows(&ctl.jam.picks, pick_rows(&picks));
            (jam.set_asked_for("Wilhelmina Featherst".into()), jam.set_asked_for_mark("(2)".into()));
            for (pane, name) in ["share", "people", "requests"].into_iter().enumerate() {
                jam.set_pane(pane as i32);
                seen.push(drawn(name));
                // In the low window the code has the pane to itself, once it is asked for.
                if pane == 0 && height < 600.0 {
                    let at = slint::LogicalPosition::new(688.0, 314.0);
                    for event in [WindowEvent::PointerPressed { position: at, button: PointerEventButton::Left }, WindowEvent::PointerReleased { position: at, button: PointerEventButton::Left }] {
                        window.dispatch_event(event);
                    }
                    seen.push(drawn("share-code"));
                }
            }
            (jam.set_silent(true), jam.set_state("Waiting for the first song".into()), jam.set_ends(left_words(700, Some(15)).into()));
            seen.push(drawn("requests-silent"));
            jam.set_away(true);
            seen.push(drawn("away"));
            jam.set_open(false);
            seen.push(drawn("closed"));
            (jam.set_open(true), jam.set_away(false), jam.set_silent(false), jam.set_state("".into()), jam.set_ends("".into()), jam.set_pane(0));
            let count = seen.len();
            seen.sort();
            seen.dedup();
            assert_eq!(seen.len(), count, "two of them look the same");
        }
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Before Start, at both sizes of a laptop and with nothing scrolled, the host reads
    /// the owner's three (21 Dec): anyone with the link can search the whole library by title; on,
    /// guests control playback; off, they add songs and take back their own. Each line is
    /// whole inside everything that holds it, so none is under the fold.
    #[test]
    fn the_start_notice_says_all_three_in_sight_at_both_sizes() {
        use slint::private_unstable_api::re_exports::{ComplexText, ItemRc, LogicalRect, SimpleText, WindowInner};
        fn in_window(item: &ItemRc) -> LogicalRect {
            let rect = item.geometry();
            LogicalRect::new(item.map_to_window(rect.origin), rect.size)
        }
        fn text_of(item: &ItemRc) -> Option<String> {
            item.downcast::<ComplexText>().map(|text| text.as_pin_ref().text().to_string())
                .or_else(|| item.downcast::<SimpleText>().map(|text| text.as_pin_ref().text().to_string()))
        }
        // Every visible item that says this, with where each of its parents is. (Slint counts
        // an item clipped away by what holds it, such as a line scrolled out of the panel, as
        // not visible: such a line is not found at all.)
        fn find(item: &ItemRc, part: &str, parents: &mut Vec<LogicalRect>, out: &mut Vec<(LogicalRect, Vec<LogicalRect>)>) {
            if !item.is_visible() {
                return;
            }
            if text_of(item).is_some_and(|text| text.contains(part)) {
                out.push((in_window(item), parents.clone()));
            }
            parents.push(in_window(item));
            let mut child = item.first_child();
            while let Some(at) = child {
                find(&at, part, parents, out);
                child = at.next_sibling();
            }
            parents.pop();
        }
        const SAID: [&str; 3] = [
            "Anyone with the link can search your whole library by song title",
            "On, guests also control playback",
            "Off, they add songs and take back their own.",
        ];
        let _loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-start-notice")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.wire_jam();
        let jam = ctl.ui.global::<ui::Jam>();
        let window = ctl.ui.window();
        for (width, height) in [(820.0, 560.0), (1143.0, 746.0)] {
            window.set_size(slint::LogicalSize::new(width, height));
            ctl.ui.show().unwrap();
            ctl.ui.global::<ui::App>().set_signed_in(true);
            (jam.set_offered(true), jam.set_on(false), jam.set_past(0), jam.set_pane(0), jam.set_open(true), jam.set_keep_history(true));
            for _ in 0..4 {
                slint::platform::update_timers_and_animations();
                window.take_snapshot().unwrap();
            }
            let root = WindowInner::from_pub(window).window_item_rc().unwrap();
            for part in SAID {
                let mut found = Vec::new();
                find(&root, part, &mut Vec::new(), &mut found);
                assert_eq!(found.len(), 1, "{width}: {part:?} is said once");
                let (rect, parents) = &found[0];
                assert!(rect.size.height > 0.0, "{width}: {part:?} has room");
                for parent in parents.iter().filter(|parent| parent.size.width > 0.0 && parent.size.height > 0.0) {
                    assert!(rect.min_y() >= parent.min_y() - 0.5 && rect.max_y() <= parent.max_y() + 0.5,
                        "{width}: {part:?} at {rect:?} is not in sight inside {parent:?}");
                }
            }
        }
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(dir);
    }
}
