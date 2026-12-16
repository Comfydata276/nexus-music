//! The Jams this account has hosted, in the Jam panel: read from the server when the host asks
//! to see them, a page at a time, and kept nowhere here.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use chrono::{Datelike, TimeZone};
use nexus_core::nexus::account::{self, BadMessage, Refusal, Reply, WireBody};
use nexus_core::nexus::jam::history::past::{self as calls_of, After, Delete, Deleted, Done, List, One, Past, Pasts, Person, Told};
use nexus_core::nexus::jam::app::Ending;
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

/// A line of what one Jam left: the name of what comes under it, a person, or a thing done.
const HEADING: i32 = 0;
const PERSON: i32 = 1;
const DONE: i32 = 2;

/// The server writes the end of a Jam a moment after it is over here.
const WRITTEN_WITHIN: Duration = Duration::from_millis(1_500);

/// One thing asked of the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ask {
    /// The list, from its beginning or after the last of a page.
    List(Option<(u64, JamId)>),
    /// One of them, after so many people and things done.
    One { jam: JamId, people: u64, events: u64 },
    Delete(JamId),
}

pub(super) enum Said {
    List(Pasts),
    One(Told),
    Deleted,
}

/// Why there is no answer to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Unsaid {
    /// Nothing came back, or nothing that could be read.
    NoAnswer,
    /// There is nothing at that address: the server offers no Jams any more.
    NotOffered,
    TooMany,
    Refused,
    /// It answered that it could not.
    Failed,
}

impl Unsaid {
    fn words(self, what: Ask) -> &'static str {
        match self {
            Self::NoAnswer if matches!(what, Ask::Delete(_)) => "Your server didn’t answer, so this Jam may not have been deleted. Delete it again to be sure.",
            Self::NoAnswer => "Your server didn’t answer. Try again.",
            Self::NotOffered => "Your server doesn’t offer Jams at the moment.",
            Self::TooMany => "Your server has too much to do just now. Try again in a minute.",
            Self::Refused => "Your server refused this. Sign out and in again if it keeps doing so.",
            Self::Failed => "Your server couldn’t do this just now. Try again.",
        }
    }
}

#[derive(Default)]
pub(super) struct Reading {
    /// Rises with everything asked for: an answer to anything before is let go.
    turn: Cell<u64>,
    pub(super) jams: Rc<VecModel<ui::PastJam>>,
    pub(super) lines: Rc<VecModel<ui::PastLine>>,
    next: RefCell<Option<After>>,
    one: Cell<Option<JamId>>,
    /// The last person and the last thing done that were read of it.
    read: Cell<(u64, u64)>,
    /// The names of the people read of it, by number: who steered is named from them.
    names: RefCell<std::collections::HashMap<u64, Label>>,
    /// A Jam has begun or is over since the list was read.
    old: Cell<bool>,
    /// What was read last: what "Try again" asks for.
    last: Cell<Option<Ask>>,
    /// The question whether to delete one, by the number its window had.
    question: Cell<Option<i32>>,
    /// A test answers what is asked itself.
    #[cfg(test)]
    pub(super) asked: RefCell<Option<Vec<(u64, Ask)>>>,
}

impl Controller {
    pub(super) fn wire_past_jams(&self) {
        let jam = self.ui.global::<ui::Jam>();
        jam.set_past_jams(ModelRc::from(self.jam.past.jams.clone()));
        jam.set_past_lines(ModelRc::from(self.jam.past.lines.clone()));
        jam.on_open_past(|| { with(|ctl| ctl.read_past_jams(true)); });
        jam.on_open_one(|id| { with(|ctl| ctl.read_past_jam(JamId::from_hex(&id))); });
        jam.on_past_more(|| {
            with(|ctl| match ctl.ui.global::<ui::Jam>() {
                jam if jam.get_past_busy() => {}
                jam if jam.get_past_again() => if let Some(what) = ctl.jam.past.last.get() { ctl.ask_of_past(what) },
                jam if jam.get_past() == ONE => ctl.read_past_jam(None),
                _ => ctl.read_past_jams(false),
            });
        });
        jam.on_past_back(|| { with(|ctl| ctl.past_back()); });
        jam.on_delete_one(|| {
            with(|ctl| {
                let Some(one) = ctl.jam.past.one.get() else { return };
                ctl.confirm_action(
                    "Delete this Jam?",
                    "This deletes the history of this Jam from your server: who joined, when, and what was asked for and played. This can’t be undone. Your server’s nightly copies can hold it for seven nights more.",
                    "Delete this Jam",
                    move |ctl| ctl.ask_of_past(Ask::Delete(one)),
                );
                // (Not the question of the Jam that is on: that one goes when the Jam does.)
                ctl.jam.past.question.set(Some(ctl.ui.global::<ui::Prompt>().get_revision()));
            });
        });
    }

    /// From one of them to the list, and from the list to what the panel shows otherwise.
    fn past_back(&self) {
        let (jam, past) = (self.ui.global::<ui::Jam>(), &self.jam.past);
        if jam.get_past() != ONE {
            return self.forget_past_jams();
        }
        self.past_level(ALL);
        past.one.set(None);
        // (The list is as it was: nothing of it is asked for again, unless it has changed.)
        jam.set_past_more_there(past.next.borrow().is_some());
        if past.old.get() {
            self.read_past_jams(true);
        }
    }

    /// Show this of them, with nothing asked for and nothing said of it yet.
    fn past_level(&self, level: i32) {
        self.let_go_of_what_is_asked();
        let jam = self.ui.global::<ui::Jam>();
        (jam.set_past_more_there(false), jam.set_past_again(false), jam.set_past_gone(false));
        jam.set_past(level);
        self.past_keys_home();
        // A question about one that is no longer shown.
        let prompt = self.ui.global::<ui::Prompt>();
        if self.jam.past.question.take() == Some(prompt.get_revision()) && prompt.get_open() {
            self.dismiss_prompt();
        }
    }

    /// What the keyboard was on may be gone: it goes to what is always there ("Back").
    fn past_keys_home(&self) {
        let jam = self.ui.global::<ui::Jam>();
        jam.set_past_moved(jam.get_past_moved().wrapping_add(1));
    }

    /// Nothing of them is shown or held here any more.
    pub(crate) fn forget_past_jams(&self) {
        let past = &self.jam.past;
        if self.ui.global::<ui::Jam>().get_past() == NONE {
            self.let_go_of_what_is_asked();
        } else {
            self.past_level(NONE);
        }
        (past.jams.set_vec(vec![]), past.lines.set_vec(vec![]), past.names.borrow_mut().clear());
        (past.next.take(), past.one.set(None), past.old.set(false));
    }

    /// A Jam has begun, or is over: what is being looked at says so, once the server has it.
    pub(super) fn past_jams_again(&self) {
        self.jam.past.old.set(true);
        if self.ui.global::<ui::Jam>().get_past() != NONE {
            slint::Timer::single_shot(WRITTEN_WITHIN, || { with(|ctl| ctl.past_jams_now()); });
        }
    }

    fn past_jams_now(&self) {
        let jam = self.ui.global::<ui::Jam>();
        match jam.get_past() {
            ALL => self.read_past_jams(true),
            // The one that was on, and is it no more: all of it is read again.
            ONE if jam.get_past_on() && !jam.get_past_gone() => self.read_past_jam(self.jam.past.one.get()),
            _ => {}
        }
    }

    fn let_go_of_what_is_asked(&self) {
        self.jam.past.turn.set(self.jam.past.turn.get() + 1);
        let jam = self.ui.global::<ui::Jam>();
        (jam.set_past_busy(false), jam.set_past_trouble("".into()));
    }

    fn read_past_jams(&self, afresh: bool) {
        if self.ui.global::<ui::Jam>().get_past() != ALL {
            self.past_level(ALL);
        }
        let after = self.jam.past.next.borrow().as_ref().filter(|_| !afresh).map(|after| (after.started_ms, after.jam));
        self.ask_of_past(Ask::List(after));
    }

    /// `jam`: that one from its beginning. None: more of the one that is open.
    fn read_past_jam(&self, jam: Option<JamId>) {
        let (window, past) = (self.ui.global::<ui::Jam>(), &self.jam.past);
        if let Some(jam) = jam {
            let Some(row) = past.jams.iter().find(|row| row.jam == jam.to_hex().as_str()) else { return };
            (past.one.set(Some(jam)), past.read.set((0, 0)));
            (past.lines.set_vec(vec![]), past.names.borrow_mut().clear());
            (window.set_past_title(row.when), window.set_past_about(row.about), window.set_past_on(row.on));
            self.past_level(ONE);
        }
        let Some(jam) = past.one.get() else { return };
        let (people, events) = past.read.get();
        self.ask_of_past(Ask::One { jam, people, events });
    }

    /// Ask the server on a thread of its own, and show what it says if that is still what is
    /// being looked at.
    fn ask_of_past(&self, what: Ask) {
        self.let_go_of_what_is_asked();
        let turn = self.jam.past.turn.get();
        if !matches!(what, Ask::Delete(_)) {
            self.jam.past.last.set(Some(what));
        }
        let jam = self.ui.global::<ui::Jam>();
        let not_now = |words: &str| {
            jam.set_past_trouble(words.into());
            jam.set_past_again(!matches!(what, Ask::Delete(_)));
        };
        if self.settings.borrow().offline {
            return not_now("Offline mode is on. Past Jams are on your server.");
        }
        #[cfg(test)]
        if let Some(asked) = &mut *self.jam.past.asked.borrow_mut() {
            asked.push((turn, what));
            return jam.set_past_busy(true);
        }
        let Some(context) = calls::current().filter(|now| now.verified && !now.offline) else {
            return not_now("Waiting for the connection to your server.");
        };
        jam.set_past_busy(true);
        std::thread::spawn(move || {
            let said = said_by_the_server(context, what);
            post(move |ctl| ctl.past_answered(turn, what, said));
        });
    }

    fn past_answered(&self, turn: u64, what: Ask, said: Result<Said, Unsaid>) {
        if self.jam.past.turn.get() != turn {
            return;
        }
        let jam = self.ui.global::<ui::Jam>();
        let button = jam.get_past_more_there() || jam.get_past_again();
        (jam.set_past_busy(false), jam.set_past_again(false));
        match said {
            Ok(Said::List(page)) => self.show_past_jams(page, matches!(what, Ask::List(None))),
            Ok(Said::One(told)) => self.show_past_jam(told),
            Ok(Said::Deleted) => self.past_jam_deleted(),
            Err(why) => {
                jam.set_past_trouble(why.words(what).into());
                // (One that was to be deleted has its own button still.)
                jam.set_past_again(!matches!(what, Ask::Delete(_)));
            }
        }
        if button && !jam.get_past_more_there() && !jam.get_past_again() {
            self.past_keys_home();
        }
    }

    fn show_past_jams(&self, page: Pasts, afresh: bool) {
        let past = &self.jam.past;
        let year = crate::local_time::now().year();
        let rows = page.jams.iter().map(|past| row(past, year));
        if afresh {
            past.old.set(false);
            past.jams.set_vec(rows.collect::<Vec<_>>());
            self.past_keys_home();
        } else {
            past.jams.extend(rows);
        }
        self.ui.global::<ui::Jam>().set_past_more_there(page.next.is_some());
        past.next.replace(page.next);
    }

    fn show_past_jam(&self, told: Told) {
        let (jam, past) = (self.ui.global::<ui::Jam>(), &self.jam.past);
        let Some(one) = told.past else {
            // Deleted from another computer: there is nothing to try again, and nothing to delete.
            self.past_jam_leaves_the_list();
            past.lines.set_vec(vec![]);
            (jam.set_past_more_there(false), jam.set_past_gone(true), jam.set_past_on(false));
            return self.past_keys_home();
        };
        let (people, events) = past.read.get();
        past.read.set((told.people.last().map_or(people, |person| person.participant), told.events.last().map_or(events, |done| done.n)));
        // Each page goes under the last: what is being read stays where it is.
        let first = past.lines.row_count() == 0;
        let last = past.lines.row_count().checked_sub(1).and_then(|at| past.lines.row_data(at)).map(|line| line.kind);
        if !told.people.is_empty() {
            if last != Some(PERSON) {
                past.lines.push(heading(if first { "People" } else { "More people" }));
            }
            past.lines.extend(told.people.iter().map(|person| person_line(person, one.on)));
            past.names.borrow_mut().extend(told.people.iter().map(|person| (person.participant, person.name.clone())));
        }
        if !told.events.is_empty() {
            if !told.people.is_empty() || last != Some(DONE) {
                past.lines.push(heading("What was done"));
            }
            let names = past.names.borrow();
            past.lines.extend(told.events.iter().map(|done| event_line(done, done.actor.and_then(|actor| names.get(&actor)))));
        }
        let row = row(&one, crate::local_time::now().year());
        (jam.set_past_about(row.about), jam.set_past_on(one.on), jam.set_past_more_there(told.more));
        if one.on {
            // (Another computer may be hosting it: its end is told to nobody here.)
            past.old.set(true);
        }
    }

    fn past_jam_leaves_the_list(&self) {
        let past = &self.jam.past;
        let Some(one) = past.one.take() else { return };
        if let Some(at) = past.jams.iter().position(|row| row.jam == one.to_hex().as_str()) {
            past.jams.remove(at);
        }
    }

    fn past_jam_deleted(&self) {
        self.past_jam_leaves_the_list();
        self.past_level(ALL);
        self.ui.global::<ui::Jam>().set_past_more_there(self.jam.past.next.borrow().is_some());
        self.toast("Jam deleted.");
    }
}

fn said_by_the_server(context: Context, what: Ask) -> Result<Said, Unsaid> {
    let head = context.head();
    match what {
        Ask::List(after) => call(context, calls_of::LIST_PATH, account::read_reply::<Pasts>, account::encode(&List {
            head, after: after.map(|(started_ms, jam)| After { started_ms, jam }),
        })).map(Said::List),
        Ask::One { jam, people, events } => call(context, calls_of::ONE_PATH, account::read_reply::<Told>, account::encode(&One { head, jam, people, events })).map(Said::One),
        Ask::Delete(jam) => call(context, calls_of::DELETE_PATH, account::read_reply::<Deleted>, account::encode(&Delete { head, jam })).map(|_| Said::Deleted),
    }
}

fn call<T>(context: Context, path: &str, read: impl Fn(u16, &[u8]) -> Result<Reply<T>, BadMessage>, ask: Result<WireBody, BadMessage>) -> Result<T, Unsaid> {
    let answer = calls::post(context, path, ask.map_err(|_| Unsaid::Failed)?.bytes()).map_err(|_| Unsaid::NoAnswer)?;
    match read(answer.status, &answer.body) {
        Ok(Reply::Done { result, receipt }) if context.scope().accepts_receipt(&receipt) => Ok(result),
        // (Of another session, or another life of the history: asked again, it is of this one.)
        Ok(Reply::Done { .. }) => Err(Unsaid::Failed),
        Ok(Reply::Refused(why)) => Err(refused(&why)),
        _ => Err(not_read(answer.status)),
    }
}

fn refused(why: &Refusal) -> Unsaid {
    match why {
        Refusal::Busy { .. } | Refusal::TooManyTries(_) => Unsaid::TooMany,
        Refusal::NotDealtWith => Unsaid::Failed,
        _ => Unsaid::Refused,
    }
}

/// An answer that is none of the server's own to these calls, by its status alone.
fn not_read(status: u16) -> Unsaid {
    match status {
        404 | 405 => Unsaid::NotOffered,
        429 => Unsaid::TooMany,
        401 | 403 => Unsaid::Refused,
        500.. => Unsaid::Failed,
        _ => Unsaid::NoAnswer,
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

/// `year` is the one it is now: that of another is said.
fn row(past: &Past, year: i32) -> ui::PastJam {
    let this_year = at(past.started_ms, "%Y") == year.to_string();
    let when = at(past.started_ms, if this_year { "%a %-d %b, %-I:%M %P" } else { "%a %-d %b %Y, %-I:%M %P" });
    let people = if past.people == 1 { "1 person".to_owned() } else { format!("{} people", past.people) };
    let lasted = length(((past.until_ms - past.started_ms.min(past.until_ms)) / 1_000) as u32);
    let mut about = vec![if past.on { "On now".to_owned() } else { lasted }, people, count(past.songs as u32, "request")];
    if let Some(ended) = Ending::past(past.ended, past.whole).filter(|_| !past.on) {
        // First: the end of it is what a narrow panel leaves out.
        about.insert(0, ended);
    }
    ui::PastJam { jam: past.jam.to_hex().as_str().into(), when: when.into(), about: about.join(" · ").into(), on: past.on }
}

fn heading(words: &str) -> ui::PastLine {
    ui::PastLine { kind: HEADING, first: words.into(), second: "".into() }
}

fn person_line(person: &Person, on: bool) -> ui::PastLine {
    let came = clock(person.joined_ms);
    let words = match (person.gone, person.gone_ms) {
        (Some(gone), Some(ms)) => format!("{came} to {}, {}", clock(ms), match gone {
            Gone::Left => "left",
            Gone::Removed => "removed by you",
            Gone::LinkReplaced => "sent out by a new link",
            Gone::NotBack => "away, and did not come back",
            Gone::Ended => "there at the end",
            Gone::Other => "for a reason this version doesn’t know",
        }),
        _ if on => format!("Came at {came}"),
        _ => format!("Came at {came}, not known when they left"),
    };
    ui::PastLine { kind: PERSON, first: person.name.as_str().into(), second: words.into() }
}

/// `by`: the name of the guest who steered, if they are among the people read.
fn event_line(done: &Done, by: Option<&Label>) -> ui::PastLine {
    let who = |nobody| done.name.as_ref().map_or(nobody, Label::as_str);
    let guest = by.map_or("A guest", Label::as_str);
    // (The host's own are kept as the host's, 0; what the player did by itself is nobody's.)
    let a_guests = done.actor.is_some_and(|actor| actor > 0);
    let song = done.title.as_ref().map(|title| title.as_str()).filter(|title| !title.is_empty()).map_or("a song".to_owned(), |title| format!("“{title}”"));
    let by = done.artist.as_ref().map(|artist| artist.as_str()).filter(|artist| !artist.is_empty()).map_or(String::new(), |artist| format!(" by {artist}"));
    let asked = if done.participant.is_some() { format!(", asked for by {}", who("a guest")) } else { String::new() };
    let words = match done.what {
        Did::Added => format!("{} asked for {song}{by}", who("A guest")),
        Did::Withdrawn => format!("{} took back {song}", who("A guest")),
        Did::Moved => {
            let who = if a_guests { guest } else { "You" };
            match (done.before, done.after) {
                (Some(before), Some(after)) => format!("{who} moved {song} from {before} to {after}"),
                _ => format!("{who} moved {song}"),
            }
        }
        Did::HostRemoved => format!("You removed {song}{asked}"),
        Did::Played => format!("Played {song}{by}{asked}"),
        Did::Skipped if a_guests => format!("{guest} skipped {song}{asked}"),
        Did::Skipped => format!("Skipped {song}{asked}"),
        Did::LinkReplaced => "You replaced the link, and everyone was sent out".to_owned(),
        // J6: a guest's steering, named from the event's actor.
        Did::Removed => format!("{guest} took {song} out of the queue"),
        Did::Jumped => format!("{guest} played {song} from the queue"),
        Did::WentBack => format!("{guest} went back to {song}"),
        Did::Cleared => match done.before {
            Some(1) => format!("{guest} cleared the queue: 1 song"),
            Some(count) => format!("{guest} cleared the queue: {count} songs"),
            None => format!("{guest} cleared the queue"),
        },
        Did::Paused => format!("{guest} paused {song}"),
        Did::Resumed => format!("{guest} played {song} on"),
        Did::Seeked => format!("{guest} moved through {song}"),
        Did::Shuffle => format!("{guest} turned shuffle {}", if done.after == Some(1) { "on" } else { "off" }),
        Did::Repeat => match done.after {
            Some(1) => format!("{guest} set repeat to the whole queue"),
            Some(2) => format!("{guest} set repeat to one song"),
            _ => format!("{guest} turned repeat off"),
        },
        Did::Other if done.title.is_some() => format!("Something this version doesn’t know was done with {song}"),
        Did::Other => "Something this version doesn’t know was done".to_owned(),
    };
    ui::PastLine { kind: DONE, first: clock(done.at_ms).into(), second: words.into() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::nexus::jam::text::Shown;

    const THEN: u64 = 1_700_000_000_000;

    fn past() -> Past {
        Past { jam: JamId::from_bytes([1; 16]), started_ms: THEN, until_ms: THEN + 3 * 3_600_000 + 60_000, on: false, whole: true, people: 2, songs: 9, ended: Some(Ending::Ended) }
    }

    #[test]
    fn a_jam_is_told_in_one_line() {
        let about = |past: Past| row(&past, 2026).about.to_string();
        let lasted = length(3 * 3_600 + 60);
        assert_eq!(about(past()), format!("{lasted} · 2 people · 9 requests"));
        assert_eq!(about(Past { people: 1, songs: 1, whole: false, ..past() }), format!("Incomplete · {lasted} · 1 person · 1 request"));
        assert_eq!(about(Past { whole: false, ended: None, ..past() }), format!("Incomplete · {lasted} · 2 people · 9 requests"), "the server stopped");
        // The server's own ends, said as what they were (J5b).
        for (ended, words) in [
            (Ending::Quiet, "Ended after 15 minutes with nothing playing"),
            (Ending::TwelveHours, "Ended after 12 hours"),
            (Ending::HostLost, "Ended when the server lost contact with the host"),
        ] {
            assert_eq!(about(Past { whole: false, ended: Some(ended), ..past() }), format!("{words} · {lasted} · 2 people · 9 requests"));
        }
        assert_eq!(about(Past { on: true, whole: false, ..past() }), "On now · 2 people · 9 requests", "it is not over, and so not whole yet");
        let when = |year| row(&past(), year).when.to_string();
        assert_eq!(when(2026), at(THEN, "%a %-d %b %Y, %-I:%M %P"), "the year, when it was another");
        assert_eq!(when(2023), at(THEN, "%a %-d %b, %-I:%M %P"));
        assert!(when(2026).contains("2023") && !when(2023).contains("2023"));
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
            (Some(Gone::NotBack), false, format!("{came} to {went}, away, and did not come back")),
            (Some(Gone::Ended), false, format!("{came} to {went}, there at the end")),
            (Some(Gone::Other), false, format!("{came} to {went}, for a reason this version doesn’t know")),
        ] {
            assert_eq!(person_line(&person(gone), on).second, words.as_str());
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
            (done(Did::Other, true), "Something this version doesn’t know was done with “River”"),
            (Done { title: None, ..done(Did::Other, false) }, "Something this version doesn’t know was done"),
            // J6: a guest's steering.
            (done(Did::Removed, false), "A guest took “River” out of the queue"),
            (done(Did::Jumped, false), "A guest played “River” from the queue"),
            (done(Did::WentBack, false), "A guest went back to “River”"),
            (Done { before: Some(12), ..done(Did::Cleared, false) }, "A guest cleared the queue: 12 songs"),
            (Done { before: Some(1), ..done(Did::Cleared, false) }, "A guest cleared the queue: 1 song"),
            (done(Did::Paused, false), "A guest paused “River”"),
            (done(Did::Resumed, false), "A guest played “River” on"),
            (done(Did::Seeked, false), "A guest moved through “River”"),
            (Done { after: Some(1), ..done(Did::Shuffle, false) }, "A guest turned shuffle on"),
            (Done { after: Some(0), ..done(Did::Shuffle, false) }, "A guest turned shuffle off"),
            (Done { after: Some(2), ..done(Did::Repeat, false) }, "A guest set repeat to one song"),
        ] {
            assert_eq!(event_line(&done, None).second, words);
        }
        // Who steered is named, when they are among the people read: not the one who asked for the song.
        let jo = Label::kept("Jo").unwrap();
        for (done, words) in [
            (Done { actor: Some(2), ..done(Did::Removed, true) }, "Jo took “River” out of the queue"),
            (Done { actor: Some(2), before: Some(3), ..done(Did::Cleared, false) }, "Jo cleared the queue: 3 songs"),
            (Done { actor: Some(2), after: Some(1), ..done(Did::Shuffle, false) }, "Jo turned shuffle on"),
            (Done { actor: Some(2), after: Some(1), ..done(Did::Repeat, false) }, "Jo set repeat to the whole queue"),
            (Done { actor: Some(2), ..done(Did::Paused, false) }, "Jo paused “River”"),
            (Done { actor: Some(2), ..done(Did::Seeked, false) }, "Jo moved through “River”"),
            // A guest's move and skip are kept with the host's words, under the guest.
            (Done { actor: Some(2), before: Some(3), after: Some(1), ..done(Did::Moved, false) }, "Jo moved “River” from 3 to 1"),
            (Done { actor: Some(2), ..done(Did::Skipped, true) }, "Jo skipped “River”, asked for by Sam"),
            (Done { actor: Some(0), before: Some(3), after: Some(1), ..done(Did::Moved, false) }, "You moved “River” from 3 to 1"),
            (Done { actor: None, ..done(Did::Skipped, true) }, "Skipped “River”, asked for by Sam"),
            // A guest's own request is still theirs, and the host's own lines are not a guest's.
            (Done { actor: Some(2), ..done(Did::Added, true) }, "Sam asked for “River” by A band"),
            (Done { actor: Some(2), ..done(Did::Played, true) }, "Played “River” by A band, asked for by Sam"),
        ] {
            assert_eq!(event_line(&done, Some(&jo)).second, words);
        }
    }
    // ----- What is asked, and what is shown of the answers -----------------------------------

    use crate::config::Settings;
    use nexus_core::nexus::jam::Upto;
    use slint::platform::{Key, WindowEvent};

    fn id(at: u8) -> JamId {
        JamId::from_bytes([at; 16])
    }

    fn jam(at: u8) -> Past {
        Past { jam: id(at), ..past() }
    }

    fn upto<T, const N: usize>(all: impl IntoIterator<Item = T>) -> Upto<T, N> {
        Upto::new(all.into_iter().collect()).unwrap_or_else(|| panic!("too many"))
    }

    fn pasts(jams: &[Past], next: Option<After>) -> Result<Said, Unsaid> {
        Ok(Said::List(Pasts { jams: upto(jams.iter().copied()), next }))
    }

    fn told(past: Option<Past>, people: &[u64], events: &[u64], more: bool) -> Result<Said, Unsaid> {
        let person = |participant: &u64| Person { participant: *participant, name: Label::kept("Sam").unwrap(), joined_ms: THEN, gone_ms: Some(THEN + 1), gone: Some(Gone::Left) };
        let done = |n: &u64| Done {
            n: *n, at_ms: THEN, what: Did::Played, actor: None, participant: None, name: None, title: Some(Shown::new(&format!("River {n}"))), artist: None, before: None, after: None,
        };
        Ok(Said::One(Told {
            past, people: upto(people.iter().map(person)), events: upto(events.iter().map(done)), more,
        }))
    }

    struct Rig {
        ctl: Rc<Controller>,
        dir: std::path::PathBuf,
        _loop: crate::controller::test_loop::Loop,
    }

    impl Rig {
        fn new(name: &str) -> Self {
            let _loop = crate::controller::test_loop::take();
            let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new(name)));
            let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
            ctl.wire_jam();
            ctl.jam.past.asked.replace(Some(vec![]));
            ctl.jam_stands(Some(1), true);
            let window = ctl.ui.window();
            window.set_size(slint::LogicalSize::new(820.0, 560.0));
            ctl.ui.show().unwrap();
            ctl.ui.global::<ui::App>().set_signed_in(true);
            Self { ctl, dir, _loop }
        }

        fn jam(&self) -> ui::Jam<'_> {
            self.ctl.ui.global()
        }

        /// What has been asked since this was looked at last.
        fn asked(&self) -> Vec<(u64, Ask)> {
            std::mem::take(self.ctl.jam.past.asked.borrow_mut().as_mut().unwrap())
        }

        fn one_asked(&self) -> (u64, Ask) {
            let asked = self.asked();
            assert_eq!(asked.len(), 1, "{asked:?}");
            asked[0]
        }

        fn answer(&self, (turn, what): (u64, Ask), said: Result<Said, Unsaid>) {
            self.ctl.past_answered(turn, what, said);
        }

        /// The list, read and shown.
        fn listed(name: &str, jams: &[Past], next: Option<After>) -> Self {
            let rig = Self::new(name);
            (rig.jam().set_open(true), rig.jam().invoke_open_past());
            let asked = rig.one_asked();
            assert_eq!(asked.1, Ask::List(None));
            rig.answer(asked, pasts(jams, next));
            rig
        }

        /// And one of them, so far as the first answer went.
        fn opened(name: &str, one: Past, people: &[u64], events: &[u64], more: bool) -> Self {
            let rig = Self::listed(name, &[jam(9), one, jam(8)], None);
            rig.jam().invoke_open_one(one.jam.to_hex().as_str().into());
            let asked = rig.one_asked();
            assert_eq!(asked.1, Ask::One { jam: one.jam, people: 0, events: 0 });
            rig.answer(asked, told(Some(one), people, events, more));
            rig
        }

        fn rows(&self) -> Vec<String> {
            self.jam().get_past_jams().iter().map(|row| row.jam[..2].to_owned()).collect()
        }

        fn lines(&self) -> Vec<String> {
            self.jam().get_past_lines().iter().map(|line| match line.kind {
                HEADING => format!("# {}", line.first),
                PERSON => line.first.to_string(),
                _ => line.second.to_string(),
            }).collect()
        }

        fn settle(&self) {
            self.ctl.ui.window().take_snapshot().unwrap();
            slint::platform::update_timers_and_animations();
            self.ctl.ui.window().take_snapshot().unwrap();
            slint::platform::update_timers_and_animations();
        }

        fn key(&self, text: impl Into<slint::SharedString>) {
            let text = text.into();
            self.ctl.ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            self.ctl.ui.window().dispatch_event(WindowEvent::KeyReleased { text });
            self.settle();
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            self.ctl.release_test_window();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn another_account_is_shown_nothing_of_the_one_before() {
        let rig = Rig::opened("nexus-past-accounts", jam(1), &[1], &[1], true);
        rig.jam().invoke_past_more();
        let late = rig.one_asked();
        rig.ctl.jam_stands(Some(2), true);
        assert_eq!((rig.jam().get_past(), rig.rows().len(), rig.lines().len()), (NONE, 0, 0));
        rig.answer(late, told(Some(jam(1)), &[2], &[2], false));
        assert_eq!((rig.jam().get_past(), rig.rows().len(), rig.lines().len()), (NONE, 0, 0), "an answer to the one before");
        // And what was asked before something else was is let go as well.
        rig.jam().invoke_open_past();
        let first = rig.one_asked();
        (rig.jam().invoke_past_back(), rig.jam().invoke_open_past());
        let second = rig.one_asked();
        rig.answer(first, pasts(&[jam(1)], None));
        assert!(rig.rows().is_empty() && rig.jam().get_past_busy());
        rig.answer(second, pasts(&[jam(2)], None));
        assert_eq!((rig.rows(), rig.jam().get_past_busy()), (vec!["02".to_owned()], false));
    }

    #[test]
    fn a_page_comes_after_the_last() {
        let next = After { started_ms: 7, jam: id(20) };
        let rig = Rig::listed("nexus-past-pages", &(1..=20).map(jam).collect::<Vec<_>>(), Some(next));
        rig.jam().invoke_past_more();
        let asked = rig.one_asked();
        assert_eq!(asked.1, Ask::List(Some((7, id(20)))));
        // Pressed again while it is asked: nothing more is.
        assert!(rig.jam().get_past_more_there());
        rig.jam().invoke_past_more();
        assert_eq!(rig.asked(), []);
        // Not answered: the same again, and what was read stays.
        rig.answer(asked, Err(Unsaid::NoAnswer));
        assert_eq!((rig.rows().len(), rig.jam().get_past_again(), rig.jam().get_past_trouble().as_str()), (20, true, "Your server didn’t answer. Try again."));
        rig.jam().invoke_past_more();
        let again = rig.one_asked();
        assert_eq!(again.1, asked.1);
        rig.answer(again, pasts(&[jam(21)], None));
        assert_eq!((rig.rows().len(), rig.jam().get_past_again(), rig.jam().get_past_more_there()), (21, false, false));
    }

    /// What is being read stays where it is: a second page goes under all of the first.
    #[test]
    fn more_of_one_jam_goes_under_what_is_read() {
        let rig = Rig::opened("nexus-past-one", jam(1), &[1, 2], &[1, 2], true);
        assert_eq!(rig.lines(), ["# People", "Sam", "Sam", "# What was done", "Played “River 1”", "Played “River 2”"]);
        let before = rig.lines();
        rig.jam().invoke_past_more();
        let asked = rig.one_asked();
        assert_eq!(asked.1, Ask::One { jam: id(1), people: 2, events: 2 });
        rig.answer(asked, told(Some(jam(1)), &[3], &[3], true));
        assert_eq!(rig.lines()[..before.len()], before, "what was read has moved");
        assert_eq!(rig.lines()[before.len()..], ["# More people", "Sam", "# What was done", "Played “River 3”"]);
        rig.jam().invoke_past_more();
        rig.answer(rig.one_asked(), told(Some(jam(1)), &[], &[4], false));
        assert_eq!(rig.lines()[before.len() + 4..], ["Played “River 4”"], "no heading over what goes on");
        // From its beginning once more if it is opened again.
        (rig.jam().invoke_past_back(), rig.jam().invoke_open_one(id(1).to_hex().as_str().into()));
        assert_eq!(rig.one_asked().1, Ask::One { jam: id(1), people: 0, events: 0 });
        assert!(rig.lines().is_empty());
    }

    /// A guest's steering is told under their name, from the people read of that Jam so far.
    #[test]
    fn who_steered_is_named_from_the_people_read() {
        let person = |participant, name: &str| Person { participant, name: Label::kept(name).unwrap(), joined_ms: THEN, gone_ms: Some(THEN + 1), gone: Some(Gone::Left) };
        let steer = |n, actor, what| Done {
            n, at_ms: THEN, what, actor: Some(actor), participant: None, name: None, title: Some(Shown::new("River")), artist: None, before: None, after: None,
        };
        let rig = Rig::listed("nexus-past-names", &[jam(1)], None);
        rig.jam().invoke_open_one(id(1).to_hex().as_str().into());
        let told = |people: Vec<Person>, events: Vec<Done>, more| Ok(Said::One(Told { past: Some(jam(1)), people: upto(people), events: upto(events), more }));
        rig.answer(rig.one_asked(), told(vec![person(1, "Sam"), person(2, "Jo")], vec![steer(1, 2, Did::Paused), steer(2, 1, Did::Jumped), steer(3, 3, Did::Paused)], true));
        assert_eq!(rig.lines(), ["# People", "Sam", "Jo", "# What was done", "Jo paused “River”", "Sam played “River” from the queue", "A guest paused “River”"]);
        rig.jam().invoke_past_more();
        rig.answer(rig.one_asked(), told(vec![person(3, "Kim")], vec![steer(4, 3, Did::WentBack), steer(5, 2, Did::Seeked)], false));
        assert_eq!(rig.lines()[7..], ["# More people", "Kim", "# What was done", "Kim went back to “River”", "Jo moved through “River”"]);
        // Opened again, it is read from its beginning: no name is kept from before.
        (rig.jam().invoke_past_back(), rig.jam().invoke_open_one(id(1).to_hex().as_str().into()));
        rig.answer(rig.one_asked(), told(vec![], vec![steer(1, 2, Did::Paused)], false));
        assert_eq!(rig.lines(), ["# What was done", "A guest paused “River”"]);
    }

    #[test]
    fn offline_nothing_is_asked() {
        let rig = Rig::new("nexus-past-offline");
        rig.ctl.settings.borrow_mut().offline = true;
        rig.jam().invoke_open_past();
        assert_eq!(rig.asked(), []);
        assert!(rig.jam().get_past_trouble().starts_with("Offline mode is on.") && !rig.jam().get_past_busy());
        rig.ctl.settings.borrow_mut().offline = false;
        rig.jam().invoke_past_more();
        rig.answer(rig.one_asked(), pasts(&[jam(1)], None));
        assert_eq!((rig.rows().len(), rig.jam().get_past_trouble().as_str()), (1, ""));
        // Nor is one deleted.
        rig.jam().invoke_open_one(id(1).to_hex().as_str().into());
        rig.answer(rig.one_asked(), told(Some(jam(1)), &[], &[], false));
        rig.ctl.settings.borrow_mut().offline = true;
        (rig.jam().invoke_delete_one(), rig.ctl.prompt_confirmed(""));
        assert_eq!(rig.asked(), []);
        assert!(!rig.jam().get_past_again() && rig.jam().get_past() == ONE && !rig.jam().get_past_trouble().is_empty());
    }

    #[test]
    fn one_that_was_deleted_elsewhere_leaves_the_list() {
        let rig = Rig::listed("nexus-past-gone", &[jam(1), jam(2), jam(3)], None);
        rig.jam().invoke_open_one(id(2).to_hex().as_str().into());
        rig.answer(rig.one_asked(), told(None, &[], &[], false));
        let jam = rig.jam();
        assert!(jam.get_past_gone() && !jam.get_past_again() && !jam.get_past_more_there() && jam.get_past_trouble().is_empty(), "nothing to try again");
        jam.invoke_delete_one();
        assert!(!rig.ctl.ui.global::<ui::Prompt>().get_open(), "nothing to delete");
        jam.invoke_past_back();
        assert_eq!((rig.rows(), jam.get_past(), jam.get_past_gone()), (vec!["01".to_owned(), "03".to_owned()], ALL, false));
        assert_eq!(rig.asked(), []);
    }

    #[test]
    fn a_delete_that_failed_is_not_a_read_to_try_again() {
        let rig = Rig::opened("nexus-past-delete", jam(1), &[1], &[1], false);
        let jam = rig.jam();
        let delete = || { jam.invoke_delete_one(); rig.ctl.prompt_confirmed(""); };
        delete();
        let first = rig.one_asked();
        assert_eq!(first.1, Ask::Delete(id(1)));
        rig.answer(first, Err(Unsaid::NoAnswer));
        assert!(!jam.get_past_again() && !jam.get_past_trouble().is_empty() && !jam.get_past_busy());
        // Twice: the answer to the first is let go, and it leaves the list once.
        (delete(), delete());
        let asked = rig.asked();
        assert_eq!(asked.len(), 2);
        rig.answer(asked[0], Ok(Said::Deleted));
        assert_eq!(jam.get_past(), ONE);
        rig.answer(asked[1], Ok(Said::Deleted));
        rig.answer(asked[1], Ok(Said::Deleted));
        assert_eq!((jam.get_past(), rig.rows()), (ALL, vec!["09".to_owned(), "08".to_owned()]));
    }

    /// What an answer that is none is called, and that the question goes with the offer.
    #[test]
    fn a_refusal_is_not_called_no_answer() {
        assert_eq!(not_read(404), Unsaid::NotOffered);
        assert_eq!(not_read(405), Unsaid::NotOffered);
        assert_eq!(not_read(429), Unsaid::TooMany);
        assert_eq!(not_read(403), Unsaid::Refused);
        assert_eq!(not_read(503), Unsaid::Failed);
        assert_eq!(not_read(200), Unsaid::NoAnswer);
        assert_eq!(refused(&Refusal::NotAllowed(nexus_core::nexus::account::NotAllowed::Denied)), Unsaid::Refused);
        assert_eq!(refused(&Refusal::NotDealtWith), Unsaid::Failed);
        let rig = Rig::opened("nexus-past-refused", jam(1), &[1], &[], false);
        rig.jam().invoke_past_back();
        rig.jam().invoke_open_past();
        rig.answer(rig.one_asked(), Err(Unsaid::NotOffered));
        assert_eq!(rig.jam().get_past_trouble(), "Your server doesn’t offer Jams at the moment.");
        rig.jam().invoke_open_one(id(1).to_hex().as_str().into());
        rig.answer(rig.one_asked(), told(Some(jam(1)), &[], &[], false));
        rig.jam().invoke_delete_one();
        assert!(rig.ctl.ui.global::<ui::Prompt>().get_open());
        rig.ctl.jam_stands(Some(1), false);
        assert!(!rig.ctl.ui.global::<ui::Prompt>().get_open() && rig.jam().get_past() == NONE);
    }

    #[test]
    fn one_that_was_on_is_read_again_once_it_is_over() {
        let on = Past { on: true, whole: false, ..jam(1) };
        let rig = Rig::opened("nexus-past-on", on, &[1], &[1], false);
        assert!(rig.jam().get_past_on());
        rig.ctl.past_jams_again();
        rig.ctl.past_jams_now();
        let asked = rig.one_asked();
        assert_eq!(asked.1, Ask::One { jam: id(1), people: 0, events: 0 });
        rig.answer(asked, told(Some(jam(1)), &[1], &[1, 2], false));
        assert!(!rig.jam().get_past_on() && !rig.jam().get_past_about().contains("On now"));
        assert_eq!(rig.lines().len(), 5);
        // And the list says the same once it is gone back to.
        rig.jam().invoke_past_back();
        let asked = rig.one_asked();
        assert_eq!(asked.1, Ask::List(None));
        rig.answer(asked, pasts(&[jam(1)], None));
        assert!(!rig.ctl.jam.past.jams.row_data(0).unwrap().on);
        // One that another computer hosts ends with no word of it here: Back reads the list then.
        rig.jam().invoke_open_one(id(1).to_hex().as_str().into());
        rig.answer(rig.one_asked(), told(Some(on), &[], &[], false));
        rig.jam().invoke_past_back();
        rig.answer(rig.one_asked(), pasts(&[jam(1)], None));
        // Nothing that was over already is read again.
        rig.jam().invoke_open_one(id(1).to_hex().as_str().into());
        rig.answer(rig.one_asked(), told(Some(jam(1)), &[], &[], false));
        (rig.ctl.past_jams_again(), rig.ctl.past_jams_now());
        assert_eq!(rig.asked(), []);
    }

    /// All of it by keys alone: wherever the keyboard was, it is on something that is there
    /// after each step, and Escape goes back one step at a time.
    #[test]
    fn past_jams_are_gone_through_by_the_keyboard() {
        let rig = Rig::new("nexus-past-keys");
        rig.ctl.wire_actions();
        let (jam, prompt) = (rig.jam(), rig.ctl.ui.global::<ui::Prompt>());
        let enter = || rig.key(Key::Return);
        // So many stops on from what has the keyboard now.
        let tab = |times: usize| (0..times).for_each(|_| rig.key(Key::Tab));
        jam.set_open(true);
        rig.settle();
        rig.ctl.ui.global::<ui::App>().set_main_focus(rig.ctl.ui.global::<ui::App>().get_main_focus() + 1);
        rig.settle();
        assert!((0..200).any(|_| { tab(1); jam.get_has_keys() }), "the panel is never come to");
        // From "Start a Jam" to "Past Jams".
        tab(1);
        enter();
        assert_eq!(jam.get_past(), ALL, "Past Jams opens");
        // It is on Back before there is any answer.
        enter();
        assert_eq!(jam.get_past(), NONE, "Back");
        rig.asked();
        rig.settle();
        assert!((0..200).any(|_| { tab(1); jam.get_has_keys() }));
        tab(1);
        enter();
        let next = After { started_ms: 7, jam: id(20) };
        let twenty: Vec<Past> = (1..=20).map(|at| self::jam(at)).collect();
        rig.answer(rig.one_asked(), pasts(&twenty, Some(next)));
        rig.settle();
        assert!(jam.get_has_keys(), "it is on Back, over a list that has just come");
        // Past the twenty, on "Show more".
        tab(21);
        enter();
        let asked = rig.one_asked();
        assert_eq!(asked.1, Ask::List(Some((7, id(20)))));
        rig.answer(asked, Err(Unsaid::NoAnswer));
        rig.settle();
        enter();
        rig.answer(rig.one_asked(), pasts(&[self::jam(21)], None));
        rig.settle();
        // The button has gone, so it is on Back again. The first of them is the next.
        tab(1);
        enter();
        let asked = rig.one_asked();
        assert_eq!((jam.get_past(), asked.1), (ONE, Ask::One { jam: id(1), people: 0, events: 0 }));
        rig.answer(asked, told(Some(self::jam(1)), &[1], &[1], true));
        rig.settle();
        // From Back to "Show more", and once more while there is more.
        tab(1);
        enter();
        rig.answer(rig.one_asked(), told(Some(self::jam(1)), &[], &[2], true));
        rig.settle();
        enter();
        assert_eq!(rig.one_asked().1, Ask::One { jam: id(1), people: 1, events: 2 }, "it is on Show more still");
        rig.ctl.past_answered(rig.ctl.jam.past.turn.get(), Ask::One { jam: id(1), people: 1, events: 2 }, told(Some(self::jam(1)), &[], &[3], false));
        rig.settle();
        // Back, and "Delete this Jam" under it: asked, and called off.
        tab(1);
        enter();
        assert!(prompt.get_open(), "the question whether to delete it");
        rig.key(Key::Escape);
        assert!(!prompt.get_open() && jam.get_past() == ONE, "Escape answers the question alone");
        // Escape goes back, a step at a time, with what it was on gone each time.
        rig.key(Key::Escape);
        assert_eq!((jam.get_past(), jam.get_open()), (ALL, true));
        rig.key(Key::Escape);
        assert_eq!((jam.get_past(), jam.get_open()), (NONE, true));
        rig.key(Key::Escape);
        assert!(!jam.get_open());
        // Back itself, from the list to the panel: the window's own keys go on.
        jam.set_open(true);
        rig.settle();
        assert!((0..200).any(|_| { tab(1); jam.get_has_keys() }));
        tab(1);
        enter();
        rig.answer(rig.one_asked(), pasts(&[self::jam(1)], None));
        rig.settle();
        enter();
        assert_eq!(jam.get_past(), NONE, "Back was what it was on");
        let toggled = Rc::new(Cell::new(false));
        let toggles = toggled.clone();
        rig.ctl.ui.global::<ui::Player>().on_toggle(move || toggles.set(true));
        rig.key(" ");
        assert!(toggled.get(), "the keyboard is on nothing");
    }

    /// Each person on a PC has their own choice, on until they make one.
    #[test]
    fn the_setting_is_each_persons_own() {
        let rig = Rig::new("nexus-past-setting");
        let (ctl, jam) = (&rig.ctl, rig.jam());
        let account = |folder: &str, generation| {
            ctl.folder.replace(folder.into());
            ctl.jam_stands(Some(generation), true);
            jam.get_keep_history()
        };
        assert!(account("nexus-7-aa", 2));
        jam.invoke_set_keep_history(false);
        assert!(!jam.get_keep_history());
        assert!(account("nexus-8-bb", 3), "another's choice is none of theirs");
        assert!(!account("nexus-7-aa", 4));
        // Kept by the file, by account.
        let saved = serde_json::to_string(&*ctl.settings.borrow()).unwrap();
        let read: Settings = serde_json::from_str(&saved).unwrap();
        assert!(read.jam_history_off.iter().eq(["nexus-7-aa"]));
        jam.invoke_set_keep_history(true);
        assert!(account("nexus-8-bb", 5) && account("nexus-7-aa", 6));
        assert!(ctl.settings.borrow().jam_history_off.is_empty());
        // With nobody signed in there is nobody's to change.
        account("", 7);
        jam.invoke_set_keep_history(false);
        assert!(ctl.settings.borrow().jam_history_off.is_empty());
    }

    #[test]
    fn deleting_the_listening_history_takes_them_out_of_sight() {
        let rig = Rig::opened("nexus-past-cleared", jam(1), &[1], &[1], false);
        let owner = crate::app_nexus_calls::JournalAccount { backend_id: nexus_core::nexus::proto::BackendId::from_bytes([7; 16]), account: nexus_core::nexus::account::AccountId::new(7).unwrap() };
        rig.ctl.folder.replace(crate::config::person_folder(&owner.backend_id.to_hex(), 7));
        let said = |offered| { rig.ctl.jam_stands(Some(1), offered); crate::listening::what_goes(&rig.ctl.ui) };
        assert!(!said(false).contains("Jam"), "{}", said(false));
        assert!(said(true).contains("the history of the Jams you hosted") && said(true).contains("A Jam that is on ends"));
        rig.jam().invoke_open_past();
        rig.answer(rig.one_asked(), pasts(&[jam(1)], None));
        assert_eq!(rig.rows().len(), 1);
        rig.ctl.clear_listening_history_of(owner, false);
        assert_eq!((rig.jam().get_past(), rig.rows().len(), rig.lines().len()), (NONE, 0, 0));
    }
}
