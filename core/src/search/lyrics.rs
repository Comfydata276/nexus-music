//! Project optional lyric matches onto the device's ordered song IDs.
//! These borrowed rows are transient. The app owns the library snapshot.
use crate::nexus::lyrics::{Hit, MAX_HITS};

pub const ALL_SONGS: usize = 4;
pub const SONGS_LIMIT: usize = 60;

#[derive(Clone, Copy)]
pub enum View {
    All,
    Songs,
    /// The app has already allowed for artist and album suggestions.
    Preview { spare: usize },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Source<'a> {
    Ordinary,
    Both(Option<&'a str>),
    Lyrics(Option<&'a str>),
}

pub struct Row<'a> {
    pub id: &'a str,
    pub source: Source<'a>,
}

/// Keep the first occurrence of each ordinary ID. On All a title beyond
/// fourth place can still qualify by lyrics. Resolve against the same
/// snapshot that produced the ordinary rows. An unavailable hit consumes
/// no place. Always check for overlaps, even after the last free place.
pub fn merge<'a>(
    view: View,
    ordinary: impl IntoIterator<Item = &'a str>,
    hits: &'a [Hit],
    mut available: impl FnMut(&str) -> bool,
) -> Vec<Row<'a>> {
    let limit = match view {
        View::All => ALL_SONGS,
        View::Songs | View::Preview { .. } => SONGS_LIMIT,
    };
    let mut rows = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for id in ordinary {
        if seen.insert(id) {
            rows.push(Row { id, source: Source::Ordinary });
            if rows.len() == limit {
                break;
            }
        }
    }
    let extra = match view {
        View::All if rows.len() == ALL_SONGS => 2,
        View::All => ALL_SONGS - rows.len(),
        View::Songs => MAX_HITS,
        View::Preview { spare } => spare.min(MAX_HITS),
    };
    let capacity = rows.len() + extra;
    for hit in hits.iter().take(MAX_HITS) {
        let id = hit.id.as_str();
        if !available(id) {
            continue;
        }
        if let Some(row) = rows.iter_mut().find(|row| row.id == id) {
            if row.source == Source::Ordinary {
                row.source = Source::Both(hit.line.as_deref());
            }
        } else if rows.len() < capacity {
            rows.push(Row { id, source: Source::Lyrics(hit.line.as_deref()) });
        }
    }
    rows
}

#[cfg(test)]
mod tests;
