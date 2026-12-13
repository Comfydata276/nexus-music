//! Text that strangers and tags supply: cleaned, bounded, and never shown in `Debug`.

use super::limits::{NAME_BYTES, NAME_CHARS, QUERY_BYTES, QUERY_CHARS, SHOWN_BYTES, SHOWN_CHARS, TRACK_BYTES};
use crate::nexus::wire::{self, BadMessage, Value};
use serde::Serialize;
use serde_json::value::RawValue;
use std::fmt;

/// Joins letters in some scripts and the parts of an emoji; invisible anywhere else.
fn joiner(c: char) -> bool {
    matches!(c, '\u{200C}' | '\u{200D}' | '\u{FE00}'..='\u{FE0F}')
}

/// Has no ink, or turns the direction of what is around it.
fn hidden(c: char) -> bool {
    c.is_control() || matches!(c,
        '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}' | '\u{180B}'..='\u{180F}'
        | '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{2800}' | '\u{3164}'
        | '\u{FEFF}' | '\u{FFA0}' | '\u{FFF0}'..='\u{FFFB}' | '\u{1D173}'..='\u{1D17A}' | '\u{E0000}'..='\u{E0FFF}')
}

fn mark(c: char) -> bool {
    matches!(c, '\u{0300}'..='\u{036F}' | '\u{0483}'..='\u{0489}' | '\u{1AB0}'..='\u{1AFF}' | '\u{1DC0}'..='\u{1DFF}' | '\u{20D0}'..='\u{20FF}' | '\u{FE20}'..='\u{FE2F}')
}

/// One line of visible text: any space is one space, none at the ends; nothing hidden; a
/// joiner only between two characters beyond ASCII; no more than two marks on a letter; cut
/// to the bounds between characters.
fn clean(text: &str, chars: usize, bytes: usize) -> String {
    let mut out = String::new();
    let (mut count, mut marks, mut space) = (0, 0, false);
    let mut held = None;
    for c in text.chars() {
        if c.is_whitespace() {
            (space, held, marks) = (!out.is_empty(), None, 0);
            continue;
        }
        if hidden(c) {
            continue;
        }
        if joiner(c) {
            held = (!space && out.chars().next_back().is_some_and(|last| !last.is_ascii())).then_some(c);
            // What chooses a picture's form ends it; what joins waits for something to join.
            if held.is_none() || matches!(c, '\u{200C}' | '\u{200D}') {
                continue;
            }
        } else {
            marks = if mark(c) { marks + 1 } else { 0 };
        }
        if marks > 2 {
            continue;
        }
        let join = held.take().filter(|_| !joiner(c) && !c.is_ascii());
        let more = [space.then_some(' '), join, Some(c)];
        let more = || more.iter().flatten();
        if count + more().count() > chars || out.len() + more().map(|c| c.len_utf8()).sum::<usize>() > bytes {
            break;
        }
        count += more().count();
        out.extend(more());
        space = false;
    }
    out
}

macro_rules! text {
    ($($(#[$doc:meta])* $name:ident),+ $(,)?) => { $(
        $(#[$doc])*
        #[derive(Clone, PartialEq, Eq, Serialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($name), "(..)"))
            }
        }
    )+ };
}

text!(
    /// A nickname as everyone sees it.
    Label,
    /// A title or an artist.
    Shown,
    /// What to search for.
    Query,
    /// What a person typed, not yet judged: bounded by its frame alone.
    Typed,
    /// The library's own number for a song. Only a history has it, and no guest is sent it.
    Track,
);

/// The plain letter of a styled, ringed or boxed one: the same letter in other clothes.
fn plain(c: char) -> char {
    let at = c as u32;
    let letter = |from: u32| char::from(b'a' + ((at - from) % 26) as u8);
    match at {
        0xFF01..=0xFF5E => char::from_u32(at - 0xFEE0).unwrap_or(c),
        // Bold, italic, script, black-letter, double-struck, sans-serif and monospace: each
        // a run of capitals and a run of small ones.
        0x1D400..=0x1D6A3 => letter(0x1D400),
        0x249C..=0x24B5 => letter(0x249C),
        0x24B6..=0x24E9 => letter(0x24B6),
        0x1F110..=0x1F129 => letter(0x1F110),
        0x1F130..=0x1F149 => letter(0x1F130),
        0x1F150..=0x1F169 => letter(0x1F150),
        0x1F170..=0x1F189 => letter(0x1F170),
        _ => c,
    }
}

/// What two names that look alike have in common: what a person sees, not what is stored.
fn key(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace() && !joiner(*c)).map(plain).flat_map(char::to_lowercase).map(|c| match c {
        // The letters of "host" and of "you", and the commonest of a short name, as other alphabets draw
        // them. Each is here by its small letter, though for some only the capital is alike:
        // the Cyrillic and Greek capitals of `н` and `η` are drawn as "H".
        'а' | 'α' => 'a',
        'е' | 'ε' => 'e',
        'һ' | 'н' | 'η' | 'հ' | 'Ꮋ' | 'ꮋ' | 'ꓧ' | 'ⲏ' | 'ʜ' | 'ʰ' | 'ℋ' | 'ℌ' | 'ℍ' | 'ℎ' => 'h',
        'і' | 'ι' => 'i',
        'о' | 'ο' | 'օ' | 'ꓳ' | 'ⲟ' | 'ᴏ' | 'ᵒ' | 'ℴ' => 'o',
        'р' | 'ρ' => 'p',
        'с' => 'c',
        'ѕ' | 'Ꮪ' | 'ꮪ' | 'ꓢ' | 'ꜱ' | 'ˢ' | 'ſ' => 's',
        'т' | 'τ' | 'Ꭲ' | 'ꭲ' | 'ꓔ' | 'ⲧ' | 'ᴛ' | 'ᵗ' => 't',
        'ս' | 'ᴜ' | 'ᵘ' | 'ꓴ' => 'u',
        'у' | 'υ' | 'ү' | 'ʏ' | 'ʸ' | 'ꓬ' | 'ⲩ' => 'y',
        'х' | 'χ' => 'x',
        _ => c,
    }).collect()
}

impl Label {
    /// A nickname from what was typed, or none if nothing of it can be seen or it would read
    /// as the host's own label, or as the one the page gives to whoever is looking at it.
    pub fn typed(text: &str) -> Option<Self> {
        let name = clean(text, NAME_CHARS, NAME_BYTES);
        let letters: String = key(&name).chars().filter(|c| c.is_alphanumeric()).map(|c| if c == '0' { 'o' } else { c }).collect();
        // (The small Greek upsilon is drawn as a "u", and its capital as a "Y": either is both.)
        let kept = letters == "host" || letters.replace('u', "y") == "yoy";
        (!name.is_empty() && !kept).then_some(Self(name))
    }

    /// One that was taken once, as it is shown.
    pub fn kept(text: &str) -> Option<Self> {
        Some(Self(clean(text, NAME_CHARS, NAME_BYTES))).filter(|name| !name.0.is_empty())
    }

    /// This name, or the same with the first free number after it: "Sam (2)". `taken` is
    /// asked about each with [`Label::alike`]'s reading.
    pub fn free<'a>(self, taken: impl Iterator<Item = &'a Label>) -> Self {
        let taken: Vec<String> = taken.map(|label| key(&label.0)).collect();
        let free = |name: &str| !taken.contains(&key(name));
        if free(&self.0) {
            return self;
        }
        // One more number than there are names is always enough.
        (2..=taken.len() + 2).map(|number| {
            let end = format!(" ({number})");
            let start = clean(&self.0, NAME_CHARS - end.len(), NAME_BYTES - end.len());
            Self(start + &end)
        }).find(|label| free(&label.0)).unwrap_or(self)
    }

    pub fn alike(&self, other: &Self) -> bool {
        key(&self.0) == key(&other.0)
    }
}

impl Shown {
    /// A tag's text, fit to show.
    pub fn new(text: &str) -> Self {
        Self(clean(text, SHOWN_CHARS, SHOWN_BYTES))
    }

    /// Cut to `bytes`, for a whole that does not fit.
    pub(super) fn cut(&mut self, bytes: usize) {
        if self.0.len() > bytes {
            self.0 = clean(&self.0, SHOWN_CHARS, bytes);
        }
    }
}

impl Query {
    /// What was typed, as a search: none if it is blank or longer than a search may be. It is
    /// refused, not cut: a cut search would find something else.
    pub fn typed(text: &str) -> Option<Self> {
        let query = clean(text, usize::MAX, usize::MAX);
        let fits = !query.is_empty() && query.chars().count() <= QUERY_CHARS && query.len() <= QUERY_BYTES;
        fits.then_some(Self(query))
    }

    /// One character matches only a title that is exactly it.
    pub fn whole_title_only(&self) -> bool {
        self.0.chars().count() == 1
    }
}

impl Track {
    /// None for what is no number a library would give.
    pub fn new(id: &str) -> Option<Self> {
        let fits = !id.is_empty() && id.len() <= TRACK_BYTES && !id.chars().any(|c| c.is_whitespace() || hidden(c));
        fits.then(|| Self(id.to_owned()))
    }
}

impl Typed {
    pub fn new(text: &str) -> Self {
        Self(text.to_owned())
    }
}

/// Text already in its one clean form, as the other side must have sent it.
fn read_clean<T>(raw: &RawValue, make: impl FnOnce(&str) -> Option<T>, text: impl FnOnce(&T) -> &str) -> Result<T, BadMessage> {
    wire::read_text(raw, |given| make(given).and_then(|it| (text(&it) == given).then_some(it)))
}

/// Whether it reads as "Host" is asked only of what is typed: the server and the apps know
/// different letters that look like its own, as they are released apart, and the name of one
/// guest must never make a whole message unreadable.
impl Value for Label {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        read_clean(raw, Self::kept, Self::as_str)
    }
}

impl Value for Shown {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        read_clean(raw, |text| Some(Self::new(text)), Self::as_str)
    }
}

impl Value for Query {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        read_clean(raw, Self::typed, Self::as_str)
    }
}

impl Value for Track {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        wire::read_text(raw, Self::new)
    }
}

impl Value for Typed {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        wire::read_text(raw, |text| Some(Self(text.to_owned())))
    }
}
