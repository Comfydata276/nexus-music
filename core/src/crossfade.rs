//! Crossfade: whether two songs blend, for how long, and how they are joined.
//!
//! The phone asks; Windows has a rule of its own (`src/audio/engine.rs`) and doesn't. When to begin
//! holding a song's ending, the held sound itself, the cut and the mixing stay with the app, as they
//! follow its player.
//!
//! Three questions, in the order they come up:
//! 1. [`length`]: do these two blend, and for how long? Asked again whenever either length, the
//!    setting, the next entry or repeat changes. (A song the server converts has no length until
//!    all of it is there: "not known" is often only the first answer.)
//! 2. [`while_held`]: the setting or a length changed with the ending held. What of the new answer counts?
//! 3. [`join`]: the new song's sound is here. How are they joined, with what is left of the old one?
//!
//! Nothing is remembered here between them. Lengths are in milliseconds, and are those of the
//! whole join: songs that fade out and then in have half of it each.

use serde::{Deserialize, Serialize};

use crate::levelling::{AlbumPlace, runs_on};

/// Under this there is no blend: the songs follow each other plainly.
pub const SHORTEST_MS: u32 = 1_000;

/// Why a join is a plain one, as with crossfade off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Plain {
    /// Crossfade is off.
    Off,
    /// Nothing comes after the old song.
    NothingNext,
    /// The new song carries on the album of the old one.
    Album,
    /// How long one of the songs is, isn't known (yet).
    LengthNotKnown,
    /// A third of one of the songs is less than the shortest blend.
    TooShort,
    /// Too little of the old song was left once the new one's sound was here.
    Late,
    /// The setting was changed to more than was left of the old song.
    SettingChanged,
    /// The app can neither mix nor fade samples of this kind.
    Samples,
}

/// One of the two songs of a join.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Side<'a> {
    pub song_id: &'a str,
    pub place: AlbumPlace<'a>,
    /// `None` while it isn't known; 0 is taken as not known too.
    pub length_ms: Option<u32>,
}

/// What the player goes on to, by its own word (repeat counted).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Next<'a> {
    pub song: Side<'a>,
    /// The same queue entry again (repeat one, or a queue of one song on repeat).
    pub again: bool,
}

/// Whether the old song blends into what comes next, and for how long: the setting, but never more
/// than the device can do (`longest_ms`) or than a third of either song.
pub fn length(setting_ms: u32, longest_ms: u32, old: Side, next: Option<Next>) -> Result<u32, Plain> {
    if setting_ms == 0 {
        return Err(Plain::Off);
    }
    let Some(Next { song: new, again }) = next else { return Err(Plain::NothingNext) };
    // A song never carries on itself. (Without a track number the album's rule would say it does.)
    let itself = again || !old.song_id.is_empty() && old.song_id == new.song_id;
    if !itself && runs_on(old.place, new.place) {
        return Err(Plain::Album);
    }
    let known = |side: Side| side.length_ms.filter(|ms| *ms > 0).ok_or(Plain::LengthNotKnown);
    let most = setting_ms.min(longest_ms).min(known(old)? / 3).min(known(new)? / 3);
    if most < SHORTEST_MS { Err(Plain::TooShort) } else { Ok(most) }
}

/// What changed while the old song's ending was held and the blend had not begun. (Another next entry
/// is neither: what was held is dropped then, and [`length`] asked afresh.)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    /// The person moved the setting, whatever else changed with it.
    Setting,
    /// A song's length became known, or was put right.
    Length,
}

/// The length that counts from now on, where `held_ms` did and [`length`] now says `new`.
/// A plain answer is the last for this join.
///
/// A person who changes the setting gets the whole new length or, if less than that is left of the old
/// song, a plain join; never a part of what they asked for. A length put right can only shorten the
/// blend: the ending is held already, and a few milliseconds more are not worth losing it for.
pub fn while_held(change: Change, held_ms: u32, new: Result<u32, Plain>, left_ms: u32) -> Result<u32, Plain> {
    let new = new?;
    match change {
        Change::Setting if new > left_ms => Err(Plain::SettingChanged),
        Change::Setting => Ok(new),
        Change::Length => Ok(new.min(held_ms)),
    }
}

/// The form of a song's samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Samples {
    pub rate: u32,
    pub channels: u32,
    /// Whole numbers of 16 bits, the one kind the app mixes.
    pub sixteen_bit: bool,
}

/// How two songs are joined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Join {
    /// Both sound together over the old one's last `ms`.
    Mixed { ms: u32 },
    /// They can't be mixed: the old one fades out over its last `out_ms`, then the new one in over `in_ms`.
    OutThenIn { out_ms: u32, in_ms: u32 },
    Plain(Plain),
}

/// The join to make, once the new song's sound is here: of the length `ms` that counts, with
/// `left_ms` of the old song not given to the output yet. A new song that comes late is joined over
/// what is left, if that is enough to be heard as a blend.
pub fn join(ms: u32, left_ms: u32, old: Samples, new: Samples) -> Join {
    if !old.sixteen_bit || !new.sixteen_bit {
        return Join::Plain(Plain::Samples);
    }
    if (old.rate, old.channels) == (new.rate, new.channels) {
        let ms = ms.min(left_ms);
        return if ms < SHORTEST_MS { Join::Plain(Plain::Late) } else { Join::Mixed { ms } };
    }
    let in_ms = ms / 2;
    let out_ms = in_ms.min(left_ms);
    if out_ms < SHORTEST_MS / 2 { Join::Plain(Plain::Late) } else { Join::OutThenIn { out_ms, in_ms } }
}

/// How loud the old song and the new one are in a blend, `done` of it over (0 to 1): the old one falls as
/// a cosine and the new one rises as a sine, so that together they stay as loud as one. An app that
/// mixes has this in its own loop; its tests hold it to these figures.
pub fn loudness(done: f64) -> (f64, f64) {
    let turn = done.clamp(0.0, 1.0) * std::f64::consts::FRAC_PI_2;
    (turn.cos(), turn.sin())
}

#[cfg(test)]
mod tests;
