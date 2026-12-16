//! Optional, disposable results for the in-app search box. No history event,
//! playback offset or song metadata. The device resolves IDs in its own copy.
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::collections::HashSet;

use super::account::RequestHead;
use super::wire::{self, BadMessage, Fields};

pub const PATH: &str = "/nexus/api/lyrics-search";
pub const CAPABILITY: &str = "lyrics_search";
pub const WITHIN_MS: u64 = 800;
pub const REQUEST_BYTES: usize = 4096;
pub const ANSWER_BYTES: usize = 32 * 1024;
pub const MAX_HITS: usize = 20;
pub const LINE_CHARS: usize = 120;
pub const MAX_WORDS: usize = 12;
pub const MIN_WORDS: usize = 2;
pub const MAX_CHARS: usize = 200;

/// Bump when the folding in words (including text::words) changes.
pub const WORD_VERSION: u16 = 1;

/// Fold one original line at a time so a match can point back to its source.
/// Han and kana do not need spaces between characters for a phrase to match.
pub fn words(text: &str) -> Vec<String> {
    let mut spaced = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\u{300}'..='\u{36f}' => continue,
            '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{20000}'..='\u{2fa1f}' => {
                spaced.push(' ');
                spaced.push(c);
                spaced.push(' ');
            }
            _ => spaced.push(c),
        }
    }
    crate::text::words(&spaced)
}

/// Outside these limits the box still searches the device as usual.
pub fn query_words(query: &str) -> Option<Vec<String>> {
    if query.chars().count() > MAX_CHARS {
        return None;
    }
    let mut tokens = words(query);
    tokens.truncate(MAX_WORDS);
    (tokens.len() >= MIN_WORDS
        && tokens.iter().flat_map(|t| t.chars()).take(3).count() == 3)
        .then_some(tokens)
}

// No Debug on either side of this exchange.
#[derive(Serialize)]
pub struct Request {
    pub head: RequestHead,
    pub words: String,
}

impl wire::Value for Request {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        Ok(Self {
            head: fields.get("head")?,
            words: wire::plain_json(fields.0.get("words").ok_or(BadMessage::Form)?.get())?,
        })
    }

    fn check(&self) -> Result<(), BadMessage> {
        if self.words.chars().count() > MAX_CHARS { Err(BadMessage::TooLarge) } else { Ok(()) }
    }
}

impl wire::Message for Request {
    const MAX_BYTES: usize = REQUEST_BYTES;
}

#[derive(Serialize, Deserialize)]
pub struct Hit {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
pub struct Answer {
    pub hits: Vec<Hit>,
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl wire::Value for Answer {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        wire::plain_json(raw.get())
    }

    fn check(&self) -> Result<(), BadMessage> {
        if self.hits.len() > MAX_HITS { return Err(BadMessage::TooLarge); }
        let mut seen = HashSet::new();
        for hit in &self.hits {
            if !valid_id(&hit.id) || !seen.insert(&hit.id)
                || hit.line.as_ref().is_some_and(|line| line.is_empty() || line.chars().count() > LINE_CHARS
                    || super::events::clean_display_text(line) != *line)
            {
                return Err(BadMessage::Form);
            }
        }
        Ok(())
    }
}

impl wire::Message for Answer {
    const MAX_BYTES: usize = ANSWER_BYTES;
}

#[cfg(test)]
mod tests;
