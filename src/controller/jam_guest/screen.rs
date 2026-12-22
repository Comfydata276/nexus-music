//! The Jam's own screens, painted from the one [`Shown`]: the join page, the panel, the bar, Now
//! Playing and the strip (`ui/guest.slint`). Each press there is one of core's, handed on as it is.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use nexus_core::nexus::jam::app::Repeat;
use nexus_core::nexus::jam::ids::{Handle, SongId};
use nexus_core::nexus::jam::joined::aims::{self, Control};
use nexus_core::nexus::jam::joined::shown::{By, Can, Jam, Line, Looked, Name, Person, Press, Row, Shown, Stage, Stands, When};
use nexus_core::nexus::jam::joined::words;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use super::super::{with, Controller};
use crate::actions::Target;
use crate::ui;

const QUEUE: i32 = 0;
const FIND: i32 = 1;

/// What the panel's lists are painted from, and what was acted on already.
#[derive(Default)]
pub(in crate::controller) struct Screen {
    people: Rc<VecModel<ui::GuestPerson>>,
    queue: Rc<VecModel<ui::GuestSong>>,
    found: Rc<VecModel<ui::GuestFound>>,
    /// The places of `queue`, and the number they have.
    order: RefCell<Vec<SongId>>,
    /// The song the seek bar is of.
    song: Cell<Option<SongId>>,
    /// The last [`nexus_core::nexus::jam::joined::shown::Find::set`] written into the box, and
    /// the last own song that Find was opened for.
    set: Cell<u64>,
    opened: Cell<u64>,
    /// The two boxes of the join page are to be filled in anew.
    fill: Cell<bool>,
    /// Where the row was that Delete was pressed on, until it has gone.
    put_out: Cell<Option<(SongId, usize)>>,
}

macro_rules! say {
    ($say:ident: $($set:ident = $word:ident),+ $(,)?) => { $($say.$set(words::$word.into());)+ };
}

impl Controller {
    pub(crate) fn wire_guest(&self) {
        let guest = self.ui.global::<ui::Guest>();
        guest.set_offered(crate::jam_guest::offered());
        if !crate::jam_guest::offered() {
            return;
        }
        guest.set_people(ModelRc::from(self.guest.screen.people.clone()));
        guest.set_queue(ModelRc::from(self.guest.screen.queue.clone()));
        guest.set_found(ModelRc::from(self.guest.screen.found.clone()));
        let say = self.ui.global::<ui::Say>();
        say!(say:
            set_join_a_jam = JOIN_A_JAM, set_jam_link = JAM_LINK, set_paste = PASTE, set_your_name = YOUR_NAME, set_name_rule = NAME_RULE, set_where_it_plays = WHERE_IT_PLAYS,
            set_may_be_kept = MAY_BE_KEPT, set_join = JOIN, set_joining = JOINING, set_cancel = CANCEL, set_open_in_browser = OPEN_IN_BROWSER, set_join_again = JOIN_AGAIN,
            set_in_a_jam = IN_A_JAM, set_leave = LEAVE, set_here_now = HERE_NOW, set_host = HOST, set_host_does = HOST_DOES, set_you = YOU, set_gone = GONE, set_picked_by = PICKED_BY,
            set_take_back = TAKE_BACK, set_taking_back = TAKING_BACK, set_play_now = PLAY_NOW, set_clear_queue = CLEAR_QUEUE, set_queue_empty = QUEUE_EMPTY,
            set_find_a_song = FIND_A_SONG, set_find_hint = FIND_HINT, set_try_again = TRY_AGAIN, set_add = ADD, set_adding = ADDING, set_added = ADDED,
        );

        guest.on_join(|| { with(Self::guest_join_pressed); });
        guest.on_leave(|| { with(|ctl| ctl.guest_press(Press::Leave)); });
        guest.on_dismiss(|| { with(|ctl| ctl.guest_press(Press::Dismiss)); });
        guest.on_open_browser(|| {
            with(|ctl| {
                let shown = ctl.guest.shown.borrow().clone();
                if let Some(address) = shown.ended.as_ref().map_or(&shown.door.browser, |ended| &ended.browser) {
                    crate::update::open_in_browser(address);
                }
            });
        });

        guest.on_toggle(|| { with(|ctl| { ctl.guest_takes(Control::Toggle); }); });
        guest.on_next(|| { with(|ctl| { ctl.guest_takes(Control::Next); }); });
        guest.on_previous(|| { with(|ctl| { ctl.guest_takes(Control::Previous); }); });
        guest.on_shuffle(|| { with(|ctl| { ctl.guest_takes(Control::Shuffle); }); });
        guest.on_cycle_repeat(|| { with(|ctl| { ctl.guest_takes(Control::Repeat); }); });
        guest.on_seek(|seconds| { with(|ctl| { ctl.guest_takes(Control::Seek { to_ms: (f64::from(seconds.max(0.0)) * 1_000.0) as u64 }); }); });

        guest.on_clear(|| { with(Self::guest_clear); });
        guest.on_jump(|entry| of_entry(&entry, Press::Jump));
        guest.on_remove(|entry| of_entry(&entry, Press::Remove));
        guest.on_take_back(|entry| of_entry(&entry, Press::TakeBack));
        guest.on_put_out(|entry| {
            with(|ctl| {
                let at = ctl.guest.screen.queue.iter().position(|row| row.entry == entry);
                ctl.guest.screen.put_out.set(SongId::from_hex(&entry).zip(at));
            });
        });
        guest.on_row_menu(|entry, x, y| { with(|ctl| ctl.guest_row_menu(&entry, x, y)); });
        guest.on_moved(|from, by, order| { with(|ctl| ctl.guest_moved(from, by, order)); });

        guest.on_typed(|| {
            with(|ctl| {
                let text = ctl.ui.global::<ui::Guest>().get_box();
                ctl.guest_press(Press::Type(text.into()));
            });
        });
        guest.on_search(|| { with(|ctl| ctl.guest_press(Press::Search)); });
        guest.on_try_again(|| { with(|ctl| ctl.guest_press(Press::SearchAgain)); });
        guest.on_choose(|handle| of_found(&handle, Press::Choose));
        guest.on_add(|handle| of_found(&handle, |handle| Press::Add(handle, When::Later)));
        guest.on_found_menu(|handle, x, y| { with(|ctl| ctl.guest_found_menu(&handle, x, y)); });
    }

    // ----- What is pressed there ---------------------------------------------------------------

    fn guest_join_pressed(self: &Rc<Self>) {
        let guest = self.ui.global::<ui::Guest>();
        let not = self.guest_joins(&guest.get_link(), &guest.get_name());
        self.guest_door(&self.guest.shown.borrow());
        if let Some(words) = not {
            guest.set_link_wrong("".into());
            guest.set_name_wrong("".into());
            guest.set_wrong(words.into());
            guest.set_browser(false);
        }
    }

    fn guest_clear(self: &Rc<Self>) {
        let asks = self.guest.shown.borrow().jam.as_ref().is_some_and(|jam| jam.controls.clear == Can::Yes);
        if !asks {
            return self.guest_press(Press::Clear);
        }
        self.confirm_action(words::CLEAR_QUESTION, "", words::CLEAR, |ctl| ctl.guest_press(Press::Clear));
        self.guest.question.set(Some(self.ui.global::<ui::Prompt>().get_revision()));
    }

    fn guest_moved(self: &Rc<Self>, from: i32, by: i32, order: i32) {
        // (The rows are others than those under the pointer when it went down.)
        if order != self.ui.global::<ui::Guest>().get_order() {
            return self.toast_note(words::CHANGED);
        }
        let press = {
            let shown = self.guest.shown.borrow();
            shown.jam.as_ref().zip(usize::try_from(from).ok()).and_then(|(jam, from)| aims::dragged(&jam.queue, from, by.into()))
        };
        if let Some(press) = press {
            self.guest_press(press);
        }
    }

    fn guest_row_menu(&self, entry: &str, x: f32, y: f32) {
        let Some(entry) = SongId::from_hex(entry) else { return };
        let shown = self.guest.shown.borrow();
        // (Grey ones are there too, and say why when they are pressed.)
        let Some(jam) = shown.jam.as_ref() else { return };
        let Some(row) = jam.queue.iter().chain(&jam.later).find(|row| row.entry == entry) else { return };
        let icons = self.ui.global::<ui::Icons>();
        let mut entries = Vec::new();
        if jam.controls.rows != Can::Hidden {
            entries.push(self.entry(&format!("{PLAY}{}", entry.to_hex()), words::PLAY_NOW, icons.get_play_fill()));
            // (Those with a place are dragged.)
            if jam.later.iter().any(|row| row.entry == entry) {
                entries.push(self.entry(&format!("{PLAY_NEXT}{}", entry.to_hex()), words::PLAY_NEXT, icons.get_list_start()));
            }
        }
        if row.take_back != Can::Hidden {
            entries.push(self.entry(&format!("{TAKE_BACK}{}", entry.to_hex()), words::TAKE_BACK, icons.get_x()));
        } else if jam.controls.rows != Can::Hidden {
            entries.push(self.entry(&format!("{REMOVE}{}", entry.to_hex()), words::REMOVE, icons.get_x()));
        }
        if !entries.is_empty() {
            self.open_menu(Target::None, "", entries, x, y);
        }
    }

    fn guest_found_menu(&self, handle: &str, x: f32, y: f32) {
        let Some(handle) = Handle::from_hex(handle) else { return };
        let shown = self.guest.shown.borrow();
        let Some(jam) = shown.jam.as_ref() else { return };
        if !jam.find.results.iter().any(|found| found.handle == handle && found.stands != Stands::Adding) {
            return;
        }
        let icons = self.ui.global::<ui::Icons>();
        let entry = |act: &str, label: &str, icon| self.entry(&format!("{act}{}", handle.to_hex()), label, icon);
        let mut entries = Vec::new();
        if jam.controls.next != Can::Hidden {
            entries.push(entry(FOUND_NOW, words::PLAY_NOW, icons.get_play_fill()));
            entries.push(entry(FOUND_NEXT, words::PLAY_NEXT, icons.get_list_start()));
        }
        entries.push(entry(FOUND_LATER, words::ADD_TO_QUEUE, icons.get_list_end()));
        self.open_menu(Target::None, "", entries, x, y);
    }

    /// An entry of one of those two menus; false: it is another's.
    pub(crate) fn guest_menu(self: &Rc<Self>, id: &str) -> bool {
        let entry = |act: &str| id.strip_prefix(act).and_then(SongId::from_hex);
        let found = |act: &str| id.strip_prefix(act).and_then(Handle::from_hex);
        let press = entry(PLAY).map(Press::Jump)
            .or_else(|| entry(PLAY_NEXT).map(|entry| Press::Move { entry, after: None }))
            .or_else(|| entry(REMOVE).map(Press::Remove))
            .or_else(|| entry(TAKE_BACK).map(Press::TakeBack))
            .or_else(|| found(FOUND_NOW).map(|handle| Press::Add(handle, When::Now)))
            .or_else(|| found(FOUND_NEXT).map(|handle| Press::Add(handle, When::Next)))
            .or_else(|| found(FOUND_LATER).map(|handle| Press::Add(handle, When::Later)));
        let Some(press) = press else { return false };
        self.close_menu();
        self.guest_press(press);
        true
    }

    /// A menu goes with the row it was opened on.
    fn guest_keeps_menu(&self, now: &Shown) {
        let menu = self.ui.global::<ui::Menu>();
        let first = menu.get_entries().row_data(0).map(|entry| entry.id).unwrap_or_default();
        let Some((_, of)) = first.starts_with(MENU).then(|| first.rsplit_once(':')).flatten() else { return };
        let there = now.jam.as_ref().is_some_and(|jam| {
            SongId::from_hex(of).is_some_and(|entry| jam.queue.iter().chain(&jam.later).any(|row| row.entry == entry))
                || Handle::from_hex(of).is_some_and(|handle| jam.find.results.iter().any(|found| found.handle == handle))
        });
        if menu.get_open() && !there {
            self.close_menu();
        }
    }

    // ----- What is painted ---------------------------------------------------------------------

    /// Another account: what was typed on the join page goes with the last one, and the rules
    /// count from the beginning again.
    pub(super) fn guest_screen_anew(&self) {
        let screen = &self.guest.screen;
        (screen.set.set(0), screen.opened.set(0), screen.fill.set(true));
    }

    fn guest_door(&self, now: &Shown) {
        let guest = self.ui.global::<ui::Guest>();
        let text = |words: &Option<String>| words.as_deref().unwrap_or_default().into();
        guest.set_link_wrong(text(&now.door.link_wrong));
        guest.set_name_wrong(text(&now.door.name_wrong));
        guest.set_wrong(text(&now.door.wrong));
        guest.set_browser(now.door.browser.is_some());
    }

    pub(super) fn guest_screen(self: &Rc<Self>, was: &Shown, now: &Shown) {
        let (guest, screen) = (self.ui.global::<ui::Guest>(), &self.guest.screen);
        self.guest_keeps_menu(now);
        self.guest_door(now);
        let out = was.stage == Stage::In && now.stage != Stage::In;
        let fill = screen.fill.replace(false) || out;
        if fill || was.door.link != now.door.link {
            guest.set_link(now.door.link.as_str().into());
        }
        if fill || was.door.name != now.door.name {
            guest.set_name(now.door.name.as_str().into());
        }
        let ended = now.ended.as_ref();
        guest.set_ended(ended.map(|ended| ended.words.as_str()).unwrap_or_default().into());
        guest.set_again(ended.is_some_and(|ended| ended.again));
        guest.set_ended_browser(ended.is_some_and(|ended| ended.browser.is_some()));

        match &now.jam {
            Some(jam) => {
                if was.stage != Stage::In {
                    guest.set_pane(QUEUE);
                }
                self.guest_player(jam);
                self.guest_lists(was.jam.as_ref(), jam);
                self.guest_finds(jam);
            }
            None if was.jam.is_some() => self.guest_wipes(),
            None => {}
        }
        if now.stage == Stage::In {
            guest.set_door_spent(true);
        }
        // (After what is in it, so that nothing of the last one is seen for a moment.)
        guest.set_stage(match now.stage {
            Stage::Door => 0,
            Stage::Joining => 1,
            Stage::In => 2,
            Stage::Over => 3,
        });
        // What is said there is said over the page where the panel is not in sight.
        let linked = self.ui.global::<ui::Linked>();
        if !self.ui.global::<ui::Jam>().get_open() || linked.get_has_connect() && linked.get_open() {
            let refused = now.door.wrong.as_ref().or(now.door.link_wrong.as_ref()).or(now.door.name_wrong.as_ref());
            if let Some(ended) = ended.filter(|_| out) {
                self.toast_jam(ended.words.as_str());
            } else if let Some(words) = refused.filter(|_| was.stage == Stage::Joining && now.stage == Stage::Door) {
                self.toast_jam(words.as_str());
            }
        }
    }

    fn guest_player(&self, jam: &Jam) {
        let guest = self.ui.global::<ui::Guest>();
        guest.set_strip(jam.strip.as_str().into());
        guest.set_line(match jam.line {
            Line::Steady => 0,
            Line::Reconnecting => 1,
            Line::HostAway => 2,
        });
        guest.set_rule(jam.rule.as_str().into());
        guest.set_me(words::in_as(&jam.me.whole()).into());
        guest.set_instead(jam.instead.as_str().into());
        guest.set_working(jam.working.as_str().into());
        guest.set_room(jam.room.as_str().into());

        let song = jam.song.as_ref();
        if self.guest.screen.song.replace(song.map(|song| song.song)) != song.map(|song| song.song) {
            guest.set_seek_revision(guest.get_seek_revision().wrapping_add(1));
            // What is held on the seek bar was meant for the song before.
            if guest.get_seeking() {
                self.toast_note(words::SONG_ENDED);
            }
        }
        // (The bar goes with it, or where the host alone chooses, and so does what is held on it.)
        if song.is_none() || jam.controls.seek == Can::Hidden {
            guest.set_seeking(false);
        }
        guest.set_has_song(song.is_some());
        guest.set_title(song.map(|song| song.title.as_str()).unwrap_or_default().into());
        guest.set_artist(song.map(|song| song.artist.as_str()).unwrap_or_default().into());
        let (whose, by, mark) = whose(song.and_then(|song| song.by.as_ref()));
        (guest.set_whose(whose), guest.set_by(by), guest.set_by_mark(mark));
        guest.set_duration(song.map_or(0.0, |song| song.duration_ms as f32 / 1_000.0));
        guest.set_picture(self.guest_picture());
        self.guest_clock();

        let controls = &jam.controls;
        guest.set_can_play(can(controls.play_pause));
        guest.set_sounding(controls.sounding);
        guest.set_can_skip(can(controls.skip));
        guest.set_can_back(can(controls.back));
        guest.set_can_seek(can(controls.seek));
        guest.set_can_shuffle(can(controls.shuffle));
        guest.set_shuffle_on(controls.shuffle_on);
        guest.set_can_repeat(can(controls.repeat));
        guest.set_repeat(match controls.repeat_is {
            Repeat::Off => 0,
            Repeat::All => 1,
            Repeat::One => 2,
        });
        guest.set_can_clear(can(controls.clear));
        guest.set_can_rows(can(controls.rows));
        guest.set_can_add(can(controls.add));
        guest.set_can_next(can(controls.next));
    }

    /// Four times a second too: the view says where the song was and that it goes on.
    pub(super) fn guest_clock(&self) {
        self.ui.global::<ui::Guest>().set_position(self.guest_position_ms() as f32 / 1_000.0);
    }

    fn guest_lists(&self, was: Option<&Jam>, now: &Jam) {
        let (guest, screen) = (self.ui.global::<ui::Guest>(), &self.guest.screen);
        if was.is_none_or(|was| was.people != now.people) {
            screen.people.set_vec(now.people.iter().map(person).collect::<Vec<_>>());
            guest.set_people_count(now.people.len() as i32);
        }
        if was.is_some_and(|was| (&was.queue, was.more, &was.later) == (&now.queue, now.more, &now.later)) {
            return;
        }
        let mut rows: Vec<_> = now.queue.iter().enumerate().map(|(at, row)| song(row, 0, at + 1)).collect();
        if now.more > 0 {
            rows.push(ui::GuestSong { kind: 1, title: words::more_after(now.more).into(), ..Default::default() });
        }
        rows.extend(now.later.iter().map(|row| song(row, 2, 0)));
        // Delete goes on down the list: the keyboard is on the row that comes in the place of the one it took.
        let put_out = screen.put_out.get().map(|(gone, at)| (gone.to_hex(), at)).filter(|(gone, _)| guest.get_keys_on() == gone.as_str() && !rows.iter().any(|row| row.entry == gone.as_str()));
        let next = put_out.and_then(|(_, at)| next_row(&rows, at));
        if keep_rows(&screen.queue, rows, |a, b| a.kind == b.kind && a.entry == b.entry) {
            if let Some(at) = next {
                screen.put_out.set(None);
                guest.set_to_row(at as i32);
                guest.set_row_keys(guest.get_row_keys().wrapping_add(1));
            } else {
                guest.set_gone(guest.get_gone().wrapping_add(1));
            }
        }
        guest.set_places(now.queue.len() as i32);
        let order: Vec<_> = now.queue.iter().map(|row| row.entry).collect();
        if screen.order.replace(order.clone()) != order {
            guest.set_order(guest.get_order().wrapping_add(1));
        }
    }

    fn guest_finds(&self, now: &Jam) {
        let (guest, screen, panel) = (self.ui.global::<ui::Guest>(), &self.guest.screen, self.ui.global::<ui::Jam>());
        let find = &now.find;
        if find.set > screen.set.replace(find.set) {
            guest.set_box(find.text.as_str().into());
        }
        guest.set_note(find.note.as_str().into());
        guest.set_search_again(find.again);
        let rows = find.results.iter().map(|found| ui::GuestFound {
            handle: found.handle.to_hex().into(),
            title: found.title.as_str().into(),
            artist: found.artist.as_str().into(),
            stands: match found.stands {
                Stands::Ready => 0,
                Stands::Adding => 1,
                Stands::Added => 2,
            },
        }).collect::<Vec<_>>();
        // The button that was pressed is not there while it is answered, nor after.
        let answers = |row: &ui::GuestFound| row.stands != 0 && screen.found.iter().any(|was| was.handle == row.handle && was.stands == 0);
        let mut gone = rows.iter().any(answers);
        gone |= keep_rows(&screen.found, rows, |a, b| a.handle == b.handle);
        if let Some(own) = now.own.filter(|own| own.is == Looked::OpenFind && own.n > screen.opened.get()) {
            screen.opened.set(own.n);
            self.ui.global::<ui::Linked>().set_open(false);
            guest.set_pane(FIND);
            panel.set_open(true);
        }
        if gone && panel.get_has_keys() && guest.get_pane() == FIND {
            guest.set_to_box(guest.get_to_box().wrapping_add(1));
        }
    }

    /// Nothing of a Jam that is over is kept: not its songs, nor who was there.
    fn guest_wipes(&self) {
        let (guest, screen) = (self.ui.global::<ui::Guest>(), &self.guest.screen);
        (screen.people.set_vec(Vec::new()), screen.queue.set_vec(Vec::new()), screen.found.set_vec(Vec::new()));
        screen.order.borrow_mut().clear();
        (screen.song.set(None), screen.put_out.set(None), guest.set_seeking(false));
        for unset in [
            ui::Guest::set_strip, ui::Guest::set_rule, ui::Guest::set_me, ui::Guest::set_title, ui::Guest::set_artist, ui::Guest::set_by, ui::Guest::set_by_mark,
            ui::Guest::set_instead, ui::Guest::set_working, ui::Guest::set_room, ui::Guest::set_box, ui::Guest::set_note,
        ] {
            unset(&guest, "".into());
        }
        (guest.set_has_song(false), guest.set_search_again(false), guest.set_people_count(0), guest.set_places(0));
        guest.set_picture(slint::Image::default());
    }
}

/// How a menu's entries are told apart from every other's: each ends in the row it was opened on.
const MENU: &str = "jam-guest-";
const PLAY: &str = "jam-guest-play:";
const PLAY_NEXT: &str = "jam-guest-play-next:";
const REMOVE: &str = "jam-guest-remove:";
const TAKE_BACK: &str = "jam-guest-take-back:";
const FOUND_NOW: &str = "jam-guest-found-now:";
const FOUND_NEXT: &str = "jam-guest-found-next:";
const FOUND_LATER: &str = "jam-guest-found-later:";

fn of_entry(entry: &str, press: impl FnOnce(SongId) -> Press) {
    if let Some(entry) = SongId::from_hex(entry) {
        with(|ctl| ctl.guest_press(press(entry)));
    }
}

fn of_found(handle: &str, press: impl FnOnce(Handle) -> Press) {
    if let Some(handle) = Handle::from_hex(handle) {
        with(|ctl| ctl.guest_press(press(handle)));
    }
}

fn can(can: Can) -> i32 {
    match can {
        Can::Hidden => 0,
        Can::Grey => 1,
        Can::Yes => 2,
    }
}

/// (The space before the number is the screen's.)
fn name(name: &Name) -> (SharedString, SharedString) {
    (name.start.as_str().into(), name.number.trim_start().into())
}

fn whose(by: Option<&By>) -> (i32, SharedString, SharedString) {
    match by {
        None => (0, "".into(), "".into()),
        Some(By::You) => (1, "".into(), "".into()),
        Some(By::Gone) => (2, "".into(), "".into()),
        Some(By::Guest(of)) => {
            let (start, number) = name(of);
            (3, start, number)
        }
    }
}

fn person(person: &Person) -> ui::GuestPerson {
    let (kind, (name, mark)) = match person {
        Person::Host => (0, Default::default()),
        Person::You(of) => (1, name(of)),
        Person::Guest(of) => (2, name(of)),
    };
    ui::GuestPerson { kind, name, mark }
}

fn song(row: &Row, kind: i32, place: usize) -> ui::GuestSong {
    let (whose, by, by_mark) = whose(row.by.as_ref());
    ui::GuestSong {
        kind, whose, by, by_mark,
        entry: row.entry.to_hex().into(),
        place: place as i32,
        title: row.title.as_str().into(),
        artist: row.artist.as_str().into(),
        take_back: can(row.take_back),
        going: row.going,
    }
}

/// The row in the place of one that went, or the last before it; never the line between, which is none.
fn next_row(rows: &[ui::GuestSong], at: usize) -> Option<usize> {
    (at..rows.len()).chain((0..at.min(rows.len())).rev()).find(|&at| rows[at].kind != 1)
}

/// Makes `model` read as `rows`. A row that stays is painted anew in its place, so that the
/// keyboard, a menu and a drag stay on it. Whether any went.
fn keep_rows<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>, same: impl Fn(&T, &T) -> bool) -> bool {
    let mut gone = false;
    for (at, row) in rows.iter().enumerate() {
        while model.row_data(at).is_some_and(|there| !rows[at..].iter().any(|row| same(row, &there))) {
            model.remove(at);
            gone = true;
        }
        match model.row_data(at) {
            Some(there) if there == *row => {}
            Some(there) if same(&there, row) => model.set_row_data(at, row.clone()),
            _ => model.insert(at, row.clone()),
        }
    }
    gone |= model.row_count() > rows.len();
    while model.row_count() > rows.len() {
        model.remove(model.row_count() - 1);
    }
    gone
}

#[cfg(test)]
mod tests;
