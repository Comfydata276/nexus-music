//! The Jams this account has hosted, in the Jam panel: read from the server when the host asks
//! to see them, a page at a time, and kept nowhere here.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use chrono::{Datelike, TimeZone};
use nexus_core::nexus::account::{self, BadMessage, Reply, WireBody};
use nexus_core::nexus::jam::history::past::{self as calls_of, After, Delete, Deleted, Done, List, One, Past, Pasts, Person, Told};
use nexus_core::nexus::jam::history::{Did, Gone};
use nexus_core::nexus::jam::ids::JamId;
use nexus_core::nexus::jam::text::Label;
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::app_nexus_calls::{self as calls, Context};
use crate::controller::{Controller, count, length, post, with};
use crate::local_time::Here;
use crate::ui;

/// What of it the panel shows: nothing, the list, or one of them.
const NONE: i32 = 0;
const ALL: i32 = 1;
const ONE: i32 = 2;

#[derive(Default)]
pub(super) struct Reading {
    /// Rises with everything asked for: an answer to anything before is let go.
    turn: Cell<u64>,
    pub(super) jams: Rc<VecModel<ui::PastJam>>,
    pub(super) people: Rc<VecModel<ui::PastPerson>>,
    pub(super) events: Rc<VecModel<ui::PastEvent>>,
    next: RefCell<Option<After>>,
    one: Cell<Option<JamId>>,
    /// The last person and the last thing done that were read of it.
    read: Cell<(u64, u64)>,
}

impl Controller {
    pub(super) fn wire_past_jams(&self) {
        let jam = self.ui.global::<ui::Jam>();
        jam.set_past_jams(ModelRc::from(self.jam.past.jams.clone()));
        jam.set_past_people(ModelRc::from(self.jam.past.people.clone()));
        jam.set_past_events(ModelRc::from(self.jam.past.events.clone()));
        jam.on_open_past(|| { with(|ctl| ctl.read_past_jams(true)); });
        jam.on_open_one(|id| { with(|ctl| ctl.read_past_jam(JamId::from_hex(&id))); });
        jam.on_past_more(|| {
            with(|ctl| match ctl.ui.global::<ui::Jam>().get_past() {
                ONE => ctl.read_past_jam(None),
                _ => ctl.read_past_jams(false),
            });
        });
        jam.on_past_back(|| {
            with(|ctl| {
                let jam = ctl.ui.global::<ui::Jam>();
                match jam.get_past() {
                    // (The list is as it was: nothing of it is asked for again.)
                    ONE => {
                        ctl.let_go_of_what_is_asked();
                        jam.set_past_more_there(ctl.jam.past.next.borrow().is_some());
                        jam.set_past(ALL);
                    }
                    _ => ctl.forget_past_jams(),
                }
            });
        });
        jam.on_delete_one(|| {
            with(|ctl| {
                let Some(one) = ctl.jam.past.one.get() else { return };
                ctl.confirm_action(
                    "Delete this Jam?",
                    "This deletes the history of this Jam from your server: who joined, when, and what was asked for and played. This can’t be undone. Your server’s nightly copies can hold it for seven nights more.",
                    "Delete this Jam",
                    move |ctl| ctl.delete_past_jam(one),
                );
            });
        });
    }

    /// Nothing of them is shown or held here any more.
    pub(super) fn forget_past_jams(&self) {
        self.let_go_of_what_is_asked();
        let (jam, past) = (self.ui.global::<ui::Jam>(), &self.jam.past);
        jam.set_past(NONE);
        (past.jams.set_vec(vec![]), past.people.set_vec(vec![]), past.events.set_vec(vec![]));
        (past.next.take(), past.one.set(None));
    }

    /// A Jam has begun, or is over: the list, if it is being looked at, says so.
    pub(super) fn past_jams_again(&self) {
        if self.ui.global::<ui::Jam>().get_past() == ALL {
            self.read_past_jams(true);
        }
    }

    fn let_go_of_what_is_asked(&self) {
        self.jam.past.turn.set(self.jam.past.turn.get() + 1);
        let jam = self.ui.global::<ui::Jam>();
        (jam.set_past_busy(false), jam.set_past_trouble("".into()));
    }

    /// Ask the server on a thread of its own, and show what it says if that is still what is
    /// being looked at.
    fn ask_of_past<T: Send + 'static>(&self, ask: impl FnOnce(Context) -> Option<T> + Send + 'static, show: impl FnOnce(&Rc<Self>, T) + Send + 'static) {
        self.let_go_of_what_is_asked();
        let turn = self.jam.past.turn.get();
        let jam = self.ui.global::<ui::Jam>();
        if self.settings.borrow().offline {
            return jam.set_past_trouble("Offline mode is on. Past Jams are on your server.".into());
        }
        let Some(context) = calls::current().filter(|now| now.verified && !now.offline) else {
            return jam.set_past_trouble("Waiting for the connection to your server.".into());
        };
        jam.set_past_busy(true);
        std::thread::spawn(move || {
            let said = ask(context);
            post(move |ctl| {
                if ctl.jam.past.turn.get() != turn {
                    return;
                }
                let jam = ctl.ui.global::<ui::Jam>();
                jam.set_past_busy(false);
                match said {
                    Some(said) => show(ctl, said),
                    None => jam.set_past_trouble("Your server didn’t answer. Try again.".into()),
                }
            });
        });
    }

    fn read_past_jams(&self, afresh: bool) {
        let jam = self.ui.global::<ui::Jam>();
        jam.set_past(ALL);
        let after = self.jam.past.next.borrow().as_ref().filter(|_| !afresh).map(|after| (after.started_ms, after.jam));
        self.ask_of_past(
            move |context| call(context, calls_of::LIST_PATH, account::read_reply::<Pasts>, account::encode(&List {
                head: context.head(), after: after.map(|(started_ms, jam)| After { started_ms, jam }),
            })),
            move |ctl, page| {
                let past = &ctl.jam.past;
                let rows: Vec<_> = page.jams.iter().map(row).collect();
                match after {
                    None => past.jams.set_vec(rows),
                    Some(_) => past.jams.extend(rows),
                }
                ctl.ui.global::<ui::Jam>().set_past_more_there(page.next.is_some());
                past.next.replace(page.next);
            },
        );
    }

    /// `jam`: that one from its beginning. None: more of the one that is open.
    fn read_past_jam(&self, jam: Option<JamId>) {
        let (window, past) = (self.ui.global::<ui::Jam>(), &self.jam.past);
        if let Some(jam) = jam {
            let Some(row) = past.jams.iter().find(|row| row.jam == jam.to_hex().as_str()) else { return };
            (past.one.set(Some(jam)), past.read.set((0, 0)));
            (past.people.set_vec(vec![]), past.events.set_vec(vec![]));
            (window.set_past_title(row.when), window.set_past_about(row.about), window.set_past_on(row.on));
            (window.set_past_more_there(false), window.set_past(ONE));
        }
        let Some(one) = past.one.get() else { return };
        let (people, events) = past.read.get();
        self.ask_of_past(
            move |context| call(context, calls_of::ONE_PATH, account::read_reply::<Told>, account::encode(&One { head: context.head(), jam: one, people, events })),
            |ctl, told| ctl.show_past_jam(told),
        );
    }

    fn show_past_jam(&self, told: Told) {
        let (jam, past) = (self.ui.global::<ui::Jam>(), &self.jam.past);
        let Some(one) = told.past else {
            // Deleted from another computer.
            jam.set_past_more_there(false);
            return jam.set_past_trouble("This Jam is no longer on your server.".into());
        };
        let (people, events) = past.read.get();
        past.read.set((told.people.last().map_or(people, |person| person.participant), told.events.last().map_or(events, |done| done.n)));
        past.people.extend(told.people.iter().map(|person| person_row(person, one.on)));
        past.events.extend(told.events.iter().map(event_row));
        let row = row(&one);
        (jam.set_past_about(row.about), jam.set_past_on(one.on), jam.set_past_more_there(told.more));
    }

    fn delete_past_jam(&self, one: JamId) {
        self.ask_of_past(
            move |context| call(context, calls_of::DELETE_PATH, account::read_reply::<Deleted>, account::encode(&Delete { head: context.head(), jam: one })),
            move |ctl, _| {
                let (jam, past) = (ctl.ui.global::<ui::Jam>(), &ctl.jam.past);
                if let Some(at) = past.jams.iter().position(|row| row.jam == one.to_hex().as_str()) {
                    past.jams.remove(at);
                }
                past.one.set(None);
                jam.set_past_more_there(past.next.borrow().is_some());
                jam.set_past(ALL);
                ctl.toast("Jam deleted.");
            },
        );
    }
}

fn call<T>(context: Context, path: &str, read: impl Fn(u16, &[u8]) -> Result<Reply<T>, BadMessage>, ask: Result<WireBody, BadMessage>) -> Option<T> {
    let answer = calls::post(context, path, ask.ok()?.bytes()).ok()?;
    match read(answer.status, &answer.body).ok()? {
        Reply::Done { result, receipt } if context.scope().accepts_receipt(&receipt) => Some(result),
        _ => None,
    }
}

// ----- In words ------------------------------------------------------------------------------

fn at(ms: u64, how: &str) -> String {
    let when = i64::try_from(ms).ok().and_then(|ms| Here.timestamp_millis_opt(ms).single());
    when.map(|when| when.format(how).to_string()).unwrap_or_default()
}

fn clock(ms: u64) -> String {
    at(ms, "%-I:%M %P")
}

fn row(past: &Past) -> ui::PastJam {
    let this_year = at(past.started_ms, "%Y") == crate::local_time::now().year().to_string();
    let when = at(past.started_ms, if this_year { "%a %-d %b, %-I:%M %P" } else { "%a %-d %b %Y, %-I:%M %P" });
    let people = if past.people == 1 { "1 person".to_owned() } else { format!("{} people", past.people) };
    let lasted = length(((past.until_ms - past.started_ms.min(past.until_ms)) / 1_000) as u32);
    let mut about = vec![if past.on { "On now".to_owned() } else { lasted }, people, count(past.songs as u32, "request")];
    if !past.whole && !past.on {
        // First: the end of it is what a narrow panel leaves out.
        about.insert(0, "Incomplete".to_owned());
    }
    ui::PastJam { jam: past.jam.to_hex().as_str().into(), when: when.into(), about: about.join(" · ").into(), on: past.on }
}

fn person_row(person: &Person, on: bool) -> ui::PastPerson {
    let came = clock(person.joined_ms);
    let words = match (person.gone, person.gone_ms) {
        (Some(gone), Some(ms)) => format!("{came} to {}, {}", clock(ms), match gone {
            Gone::Left => "left",
            Gone::Removed => "removed by you",
            Gone::LinkReplaced => "sent out by a new link",
            Gone::NotBack => "lost the connection",
            Gone::Ended => "there at the end",
        }),
        _ if on => format!("Came at {came}"),
        _ => format!("Came at {came}, not known when they left"),
    };
    ui::PastPerson { name: person.name.as_str().into(), when: words.into() }
}

fn event_row(done: &Done) -> ui::PastEvent {
    let who = |nobody| done.name.as_ref().map_or(nobody, Label::as_str);
    let song = done.title.as_ref().map(|title| title.as_str()).filter(|title| !title.is_empty()).map_or("a song".to_owned(), |title| format!("“{title}”"));
    let by = done.artist.as_ref().map(|artist| artist.as_str()).filter(|artist| !artist.is_empty()).map_or(String::new(), |artist| format!(" by {artist}"));
    let asked = if done.participant.is_some() { format!(", asked for by {}", who("a guest")) } else { String::new() };
    let words = match done.what {
        Did::Added => format!("{} asked for {song}{by}", who("A guest")),
        Did::Withdrawn => format!("{} took back {song}", who("A guest")),
        Did::Moved => match (done.before, done.after) {
            (Some(before), Some(after)) => format!("You moved {song} from {before} to {after}"),
            _ => format!("You moved {song}"),
        },
        Did::HostRemoved => format!("You removed {song}{asked}"),
        Did::Played => format!("Played {song}{by}{asked}"),
        Did::Skipped => format!("Skipped {song}{asked}"),
        Did::LinkReplaced => "You replaced the link, and everyone was sent out".to_owned(),
    };
    ui::PastEvent { when: clock(done.at_ms).into(), words: words.into() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::nexus::jam::text::Shown;

    const THEN: u64 = 1_700_000_000_000;

    fn past() -> Past {
        Past { jam: JamId::from_bytes([1; 16]), started_ms: THEN, until_ms: THEN + 3 * 3_600_000 + 60_000, on: false, whole: true, people: 2, songs: 9 }
    }

    #[test]
    fn a_jam_is_told_in_one_line() {
        let about = |past: Past| row(&past).about.to_string();
        let lasted = length(3 * 3_600 + 60);
        assert_eq!(about(past()), format!("{lasted} · 2 people · 9 requests"));
        assert_eq!(about(Past { people: 1, songs: 1, whole: false, ..past() }), format!("Incomplete · {lasted} · 1 person · 1 request"));
        assert_eq!(about(Past { on: true, whole: false, ..past() }), "On now · 2 people · 9 requests", "it is not over, and so not whole yet");
        assert!(row(&past()).when.contains("2023"), "the year, when it was another: {}", row(&past()).when);
        // A clock that was put back while it was on.
        assert!(about(Past { until_ms: THEN - 1, ..past() }).starts_with(&length(0)));
    }

    #[test]
    fn who_came_is_told_with_how_they_went() {
        let person = |gone: Option<Gone>| Person { participant: 1, name: Label::kept("Sam").unwrap(), joined_ms: THEN, gone_ms: gone.map(|_| THEN + 60_000), gone };
        let (came, went) = (clock(THEN), clock(THEN + 60_000));
        for (gone, on, words) in [
            (None, true, format!("Came at {came}")),
            (None, false, format!("Came at {came}, not known when they left")),
            (Some(Gone::Left), false, format!("{came} to {went}, left")),
            (Some(Gone::Removed), false, format!("{came} to {went}, removed by you")),
            (Some(Gone::LinkReplaced), false, format!("{came} to {went}, sent out by a new link")),
            (Some(Gone::NotBack), false, format!("{came} to {went}, lost the connection")),
            (Some(Gone::Ended), false, format!("{came} to {went}, there at the end")),
        ] {
            assert_eq!(person_row(&person(gone), on).when, words.as_str());
        }
    }

    #[test]
    fn what_was_done_is_told_in_words() {
        let done = |what, by_guest: bool| Done {
            n: 1, at_ms: THEN, what, actor: None, participant: by_guest.then_some(1), name: by_guest.then(|| Label::kept("Sam").unwrap()),
            title: Some(Shown::new("River")), artist: Some(Shown::new("A band")), before: None, after: None,
        };
        for (done, words) in [
            (done(Did::Added, true), "Sam asked for “River” by A band"),
            (done(Did::Withdrawn, true), "Sam took back “River”"),
            (Done { title: None, artist: None, ..done(Did::Withdrawn, true) }, "Sam took back a song"),
            (Done { before: Some(3), after: Some(1), ..done(Did::Moved, true) }, "You moved “River” from 3 to 1"),
            (done(Did::HostRemoved, true), "You removed “River”, asked for by Sam"),
            (done(Did::Played, true), "Played “River” by A band, asked for by Sam"),
            (done(Did::Played, false), "Played “River” by A band"),
            // (One who came after the thousandth has no name there.)
            (Done { name: None, ..done(Did::Skipped, true) }, "Skipped “River”, asked for by a guest"),
            (done(Did::LinkReplaced, false), "You replaced the link, and everyone was sent out"),
        ] {
            assert_eq!(event_row(&done).words, words);
        }
    }
}
