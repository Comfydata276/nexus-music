//! House A of the comparisons cases, as data: seven people, their songs and every play.
//!
//! For core's tests and, by `#[path]`, for the server's. So it knows neither: only what the
//! file says, and the changes V1 to V6 make to it. `house_a.json` is written once by
//! `make_house_a.py`; `expected.json` is typed by hand from the cases.

#![allow(dead_code)] // Each side uses its own part of it.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::value::RawValue;

pub const HOUSE_A: &str = include_str!("house_a.json");
pub const EXPECTED: &str = include_str!("expected.json");

#[derive(Clone, Debug, Deserialize)]
pub struct House {
    pub people: Vec<Resident>,
    pub songs: Vec<HouseSong>,
    pub plays: Vec<HousePlay>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Resident {
    pub key: String,
    /// Rises with the account's age: the lower, the older.
    pub account: u64,
    pub shown: String,
    pub email: String,
    pub switched_on: bool,
    pub held: bool,
    /// `accepted`, `on`, `off` or `not_told`.
    pub recording: String,
    pub in_comparisons: bool,
    /// Which recap notice the person was told by. It decides nothing.
    pub notice: String,
    pub usual_offset_min: Option<i16>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct HouseSong {
    pub id: String,
    pub title: String,
    pub album: String,
    pub artist: String,
    pub artists: Vec<HouseArtist>,
    pub recording_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct HouseArtist {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct HousePlay {
    pub person: String,
    pub song: String,
    pub start_ms: u64,
    pub offset_min: Option<i16>,
    pub heard_ms: Option<u32>,
    /// The play carries the artist's display name and no artist id.
    pub old_form: bool,
}

/// One table of the cases, as answers: `house_a`, `v1` … `v6`. Person's key to exact text.
pub fn expected(table: &str) -> BTreeMap<String, String> {
    let tables: BTreeMap<String, Box<RawValue>> = serde_json::from_str(EXPECTED).unwrap();
    let answers: BTreeMap<String, Box<RawValue>> = serde_json::from_str(tables[table].get()).unwrap();
    answers.into_iter().map(|(person, answer)| (person, answer.get().to_owned())).collect()
}

impl House {
    pub fn a() -> Self {
        serde_json::from_str(HOUSE_A).unwrap()
    }

    pub fn person(&mut self, key: &str) -> &mut Resident {
        self.people.iter_mut().find(|person| person.key == key).unwrap()
    }

    pub fn song(&self, id: &str) -> &HouseSong {
        self.songs.iter().find(|song| song.id == id).unwrap()
    }

    /// V1: Sam leaves.
    pub fn v1_sam_leaves(mut self) -> Self {
        self.person("sam").in_comparisons = false;
        self
    }

    /// V2: Alex switches "Include me in comparisons" on.
    pub fn v2_alex_joins(mut self) -> Self {
        self.person("alex").in_comparisons = true;
        self
    }

    /// V3: Priya switches recap recording off.
    pub fn v3_priya_stops_recording(mut self) -> Self {
        self.person("priya").recording = "off".into();
        self
    }

    /// V4: Sam leaves and Priya's recording goes off, so one person is left.
    pub fn v4_robin_alone(self) -> Self {
        self.v1_sam_leaves().v3_priya_stops_recording()
    }

    /// V5: Lee hears one more Quarry Song for exactly 30 seconds, inside December.
    pub fn v5_lee_reaches_fifty(mut self) -> Self {
        self.plays.push(HousePlay {
            person: "lee".into(),
            song: "s8".into(),
            start_ms: 1_798_286_400_000, // 26 December 22:00 at +10 h
            offset_min: Some(600),
            heard_ms: Some(30_000),
            old_form: false,
        });
        self
    }

    /// V6: Robin leaves.
    pub fn v6_robin_leaves(mut self) -> Self {
        self.person("robin").in_comparisons = false;
        self
    }
}
