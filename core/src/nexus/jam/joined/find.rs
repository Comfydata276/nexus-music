//! Searching the host's library: what the person types, and a song of their own looked for
//! there. One search at a time, the newest, and never more in a minute than the server takes.

use super::change::{Need, alike};
use super::shown::{Looked, Own, When};
use super::{AGAIN, Joined, PAUSE, Said, words};
use crate::nexus::jam::Time;
use crate::nexus::jam::app::Song;
use crate::nexus::jam::guest::{Ask, FromGuest, Matches, State, Why};
use crate::nexus::jam::limits::{MEMBER_SEARCHES_PER_MINUTE, MINUTE, QUERY_BYTES, QUERY_CHARS};
use crate::nexus::jam::text::{Shown as Text, Typed};
use crate::text::undecorated;

#[derive(Default)]
pub(super) struct Finding {
    /// What is in the box, and how often it was put there by the machine.
    pub(super) text: String,
    pub(super) set: u64,
    pub(super) note: &'static str,
    pub(super) again: bool,
    pub(super) found: Option<Vec<Song>>,

    /// What the person looks for, and that it has no answer yet.
    want: String,
    owed: bool,
    /// The one search that is out.
    pub(super) ask: Option<Asked>,
    pub(super) next: u64,
    tries: usize,
    /// When the next goes.
    pub(super) later: Option<Time>,
    times: Vec<Time>,

    /// A song of one's own library, which goes before what was typed.
    pub(super) look: Option<Look>,
    pub(super) own: Option<Own>,
}

pub(super) struct Asked {
    n: u64,
    pub(super) at: Time,
}

pub(super) struct Look {
    title: String,
    artist: String,
    when: When,
    tapped: Time,
    query: String,
    /// By title alone.
    second: bool,
    /// The box was typed in since: it is the person's.
    typed: bool,
    pub(super) put_away: bool,
}

fn fits(text: &str) -> bool {
    text.chars().count() <= QUERY_CHARS && text.len() <= QUERY_BYTES
}

/// What may be searched for of a title and an artist: cut between two words, for the host's
/// search wants every word whole.
fn query(text: &str) -> String {
    let text = Text::new(text);
    let text = text.as_str();
    if fits(text) {
        return text.to_owned();
    }
    let end = text.char_indices().map(|(at, c)| at + c.len_utf8()).take(QUERY_CHARS).take_while(|end| *end <= QUERY_BYTES).last().unwrap_or(0);
    let cut = &text[..end];
    let cut = if text[end..].starts_with(' ') { cut } else { cut.rsplit_once(' ').map_or(cut, |(whole, _)| whole) };
    Text::new(cut).as_str().to_owned()
}

impl Joined {
    fn note(&mut self, words: &'static str, again: bool) {
        (self.jam.find.note, self.jam.find.again) = (words, again);
    }

    fn found(&mut self, found: Option<Vec<Song>>) {
        self.jam.find.found = found;
        self.jam.songs.clear();
    }

    pub(super) fn typed(&mut self, text: String, now: bool) {
        let find = &mut self.jam.find;
        let want = text.trim().to_owned();
        find.text = text;
        if want == find.want && (!now || find.ask.is_some()) {
            // (What was wrong with a text too long is not wrong with none.)
            if want.is_empty() {
                self.note("", false);
            }
            return;
        }
        (find.want, find.tries, find.owed) = (want, 0, true);
        // A song of one's own is looked for first, and its answer is not for this.
        let looking = find.look.as_mut().map(|look| look.typed = true).is_some();
        if !looking {
            (find.ask, find.later) = (None, None);
        }
        if find.want.is_empty() || !fits(&find.want) {
            let words = if find.want.is_empty() { "" } else { words::SEARCH_LONG };
            (find.want, find.owed) = (String::new(), false);
            self.found(None);
            return self.note(words, false);
        }
        self.note(words::SEARCHING, false);
        if !looking {
            self.jam.find.later = Some(self.now + if now { 0 } else { PAUSE });
        }
    }

    pub(super) fn search_again(&mut self) {
        if !self.jam.find.again {
            return;
        }
        (self.jam.find.tries, self.jam.find.owed) = (0, true);
        self.note(words::SEARCHING, false);
        self.search_goes_on();
    }

    /// The line is there (again): what is out has its time again, and what waited goes.
    pub(super) fn search_goes_on(&mut self) {
        let find = &mut self.jam.find;
        if let Some(ask) = &mut find.ask {
            ask.at = self.now;
        } else if (find.owed || find.look.is_some()) && find.later.is_none() {
            self.find();
        }
    }

    pub(super) fn find(&mut self) {
        self.jam.find.later = None;
        if !self.live() {
            return;
        }
        let (now, find) = (self.now, &mut self.jam.find);
        let text = find.look.as_ref().map_or(&find.want, |look| &look.query).clone();
        if text.is_empty() {
            return;
        }
        find.times.retain(|at| now - at < MINUTE);
        if find.times.len() >= MEMBER_SEARCHES_PER_MINUTE {
            let again = find.times[0] + MINUTE + 250;
            self.look_goes_on_in_find();
            self.note(words::SEARCH_LATER, false);
            self.jam.find.later = Some(again);
            return;
        }
        find.times.push(now);
        let n = find.next;
        find.next += 1;
        find.ask = Some(Asked { n, at: now });
        self.send(Said::Frame(FromGuest::Search(Ask { n, text: Typed::new(&text) })));
    }

    /// Nothing was found out: the same again after a while, a few times, and then it is the
    /// person's.
    pub(super) fn slower(&mut self) {
        self.look_goes_on_in_find();
        let find = &mut self.jam.find;
        let Some(wait) = AGAIN.get(find.tries) else {
            (find.ask, find.owed) = (None, false);
            return self.note(words::SEARCH_BUSY, true);
        };
        if !find.owed {
            find.ask = None;
            return;
        }
        find.tries += 1;
        self.note(words::STILL_SEARCHING, false);
        self.jam.find.later = Some(self.now + self.spread_of(*wait));
    }

    fn spread_of(&mut self, wait: Time) -> Time {
        self.spread(wait)
    }

    pub(super) fn matched(&mut self, Matches { n, found }: Matches) {
        if self.jam.find.ask.as_ref().is_none_or(|ask| ask.n != n) {
            return;
        }
        self.jam.find.ask = None;
        if self.jam.find.look.is_some() {
            self.looked(found.to_vec());
            return self.search_goes_on();
        }
        (self.jam.find.owed, self.jam.find.later) = (false, None);
        self.note(if found.is_empty() { words::SEARCH_NONE } else { "" }, false);
        self.found(Some(found.to_vec()));
    }

    /// A search was refused.
    pub(super) fn not_searched(&mut self, why: Why, n: u64) {
        if self.jam.find.ask.as_ref().is_none_or(|ask| ask.n != n) {
            return;
        }
        // Refused before the host heard of it: it counts for nothing.
        if matches!(why, Why::Busy | Why::TooFast) {
            self.jam.find.times.pop();
        }
        if matches!(why, Why::Busy | Why::TooFast | Why::SearchSlow) {
            return self.slower();
        }
        self.look_goes_on_in_find();
        (self.jam.find.ask, self.jam.find.owed) = (None, false);
        let text = why == Why::Text;
        self.note(if text { words::SEARCH_BLANK } else { words::SEARCH_OFF }, !text);
    }

    // ----- A song of one's own ---------------------------------------------------------------

    pub(super) fn look_for(&mut self, title: String, artist: String, when: When) {
        if self.jam.find.look.as_ref().is_some_and(|look| (&look.title, &look.artist, look.when) == (&title, &artist, when)) || !self.may(Need::Host) {
            return;
        }
        // Where the host chooses, a song pressed to be played is only shown.
        let shows = when != When::Later && self.jam.view.as_ref().is_some_and(|view| !view.steer && view.state != State::Radio);
        if !shows && let Some(full) = self.kept() {
            let plays = when == When::Now && self.edits();
            if plays && !self.may(Need::Queue) || plays && self.plays_waiting(&title, &artist, self.now) {
                return;
            }
            return self.say(full);
        }
        self.count += 1;
        let query = query(&format!("{title} {artist}"));
        let (tapped, find) = (self.now, &mut self.jam.find);
        find.own = Some(Own { n: self.count, is: Looked::Looking });
        // What the person looks for is asked again after this.
        (find.ask, find.later) = (None, None);
        if query.is_empty() {
            find.look = None;
            self.open_find(String::new(), None);
            return self.note(words::SEARCH_BLANK, false);
        }
        find.look = Some(Look { title, artist, when, tapped, query, second: false, typed: false, put_away: false });
        self.find();
    }

    fn settle(&mut self, is: Looked) {
        if let Some(own) = &mut self.jam.find.own {
            own.is = is;
        }
    }

    /// Find a song is opened on this search, which is the person's from here on.
    fn open_find(&mut self, query: String, found: Option<Vec<Song>>) {
        self.count += 1;
        let find = &mut self.jam.find;
        (find.text, find.want, find.set, find.owed, find.tries, find.ask, find.later) = (query.clone(), query, self.count, false, 0, None, None);
        self.found(found);
        self.settle(Looked::OpenFind);
    }

    fn looked(&mut self, found: Vec<Song>) {
        let Some(mut look) = self.jam.find.look.take() else { return };
        let (steer, radio) = self.jam.view.as_ref().map_or((false, false), |view| (view.steer, view.state == State::Radio));
        let when = if radio { When::Later } else { look.when };
        // The host's come cut to what is shown of a title, and one's own is compared as much.
        let (title, artist) = (Text::new(&look.title), Text::new(&look.artist));
        let nobodys = artist.as_str().is_empty();
        let mut same = found.iter().filter(|song| alike(song.title.as_str(), title.as_str()) && (nobodys || alike(song.artist.as_str(), artist.as_str())));
        // By a title alone, or by the beginning of one, several may be meant: then none is.
        let sure = !nobodys && alike(title.as_str(), &look.title);
        let same = same.next().filter(|_| sure || same.next().is_none());
        if let Some(song) = same.filter(|_| steer || when == When::Later) {
            self.settle(Looked::Settled);
            let own = self.jam.find.own.map(|own| (own.n, look.query.clone()));
            return self.add(song.handle, song.title.as_str().to_owned(), song.artist.as_str().to_owned(), when, Some(look.tapped).filter(|_| !look.put_away), own);
        }
        // Once more by title alone, and without what is tacked on to it: every word is wanted there.
        let title = query(&undecorated(&look.title));
        if found.is_empty() && !look.second && title != look.query && !title.is_empty() {
            (look.query, look.second) = (title, true);
            self.jam.find.look = Some(look);
            return;
        }
        if look.typed {
            self.settle(Looked::Settled);
            if found.is_empty() {
                self.say(words::SEARCH_NONE);
            }
            return;
        }
        let none = found.is_empty();
        self.open_find(look.query, Some(found));
        self.note(if none { words::SEARCH_NONE } else { "" }, false);
    }

    /// It could not be looked for at once, and is not to start by itself however late it is
    /// found: it goes on as a search of the person's, where it can be seen.
    fn look_goes_on_in_find(&mut self) {
        let Some(look) = self.jam.find.look.take() else { return };
        self.jam.find.ask = None;
        if look.typed {
            return self.settle(Looked::Settled);
        }
        self.open_find(look.query, None);
        self.jam.find.owed = true;
        self.note(words::SEARCHING, false);
    }

    /// The line it was asked on is lost.
    pub(super) fn look_lost(&mut self) {
        self.look_goes_on_in_find();
        self.jam.find.ask = None;
    }

    /// Results too old to add from.
    pub(super) fn fetch_again(&mut self, own: Option<&(u64, String)>) {
        if let Some((n, query)) = own {
            if self.jam.find.own.is_none_or(|own| own.n != *n) || self.jam.find.look.is_some() {
                return;
            }
            self.open_find(query.clone(), None);
        }
        let find = &mut self.jam.find;
        if find.want.is_empty() || find.look.is_some() {
            return;
        }
        (find.tries, find.owed, find.ask) = (0, true, None);
        if own.is_some() {
            self.note(words::SEARCHING, false);
        }
        self.find();
    }
}
