//! Server input is restricted to the authenticated account and current listening life.
//! Offline input is from that profile's current-life journal. A newer life invalidates
//! the old result even if the new projection is empty.
use super::*;
use crate::{nexus::events, sync::HISTORY_LENGTH};

wire::object! { RecentRequest { head: RequestHead, cursor: Option<u64> } }
impl wire::Message for RecentRequest {
    const MAX_BYTES: usize = account::SMALL_REQUEST_MAX_BYTES;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    pub song: String,
    pub at_ms: u64,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecentPage {
    pub revision: u64,
    pub starts: Vec<Start>,
}

impl Start {
    fn valid(&self) -> bool {
        self.at_ms <= events::TIME_MAX_MS && !self.song.trim().is_empty() && events::text_ok(&self.song)
    }

    fn order(&self) -> (std::cmp::Reverse<u64>, &str) {
        (std::cmp::Reverse(self.at_ms), &self.song)
    }
}

impl RecentPage {
    fn valid(&self) -> bool {
        self.starts.len() <= HISTORY_LENGTH
            && self.starts.iter().all(Start::valid)
            && self
                .starts
                .windows(2)
                .all(|w| w[0].song != w[1].song && w[0].order() <= w[1].order())
    }
}

impl Value for RecentPage {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let page: Self = wire::plain_json(raw.get())?;
        if page.valid() { Ok(page) } else { Err(BadMessage::Form) }
    }
}
impl account::ReplyResult for RecentPage {
    const MAX_DONE_BYTES: usize = wire::BODY_MAX_BYTES;

    fn agrees(&self, _: &account::Receipt) -> bool {
        self.valid()
    }
}

fn keep_start(starts: &mut Vec<Start>, song: &str, at_ms: u64) -> bool {
    if starts.last().is_none_or(|last| last.song != song) {
        starts.push(Start {
            song: song.into(),
            at_ms,
        });
    }
    starts.len() == HISTORY_LENGTH
}

/// For S17's current-life query ordered by at_ms DESC, song ASC (binary). Stream as far
/// as needed for 100 stretches, including arbitrarily long runs of one song. The response
/// and this accumulator are bounded independently of the size of the listening history.
pub fn recent_ordered(rows: impl IntoIterator<Item = Start>) -> Result<Vec<Start>, BadMessage> {
    let mut starts = Vec::new();
    let mut previous: Option<Start> = None;
    for next in rows {
        if !next.valid() || previous.as_ref().is_some_and(|p| p.order() > next.order()) {
            return Err(BadMessage::Form);
        }
        if keep_start(&mut starts, &next.song, next.at_ms) {
            break;
        }
        previous = Some(next);
    }
    Ok(starts)
}

/// Offline journals arrive in device sequence order. Sort borrowed song IDs by the same
/// order as the server query, retaining millisecond precision and non-adjacent repeats.
pub fn recent_starts<'a>(events: impl IntoIterator<Item = &'a events::Record>) -> Vec<Start> {
    let mut sorted: Vec<_> = events
        .into_iter()
        .filter_map(|event| match event.kind() {
            events::Kind::Start { song_id, .. } => Some((std::cmp::Reverse(event.at_ms()), song_id.as_str())),
            _ => None,
        })
        .collect();
    sorted.sort_unstable();
    let mut starts = Vec::new();
    for (std::cmp::Reverse(at_ms), song) in sorted {
        if keep_start(&mut starts, song, at_ms) {
            break;
        }
    }
    starts
}
