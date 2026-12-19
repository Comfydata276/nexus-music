//! The December 2026 listening recap.

use super::lookback::{CountRule, LocalDate, Query};

/// The viewer supplies only a fallback UTC offset in minutes. Both dates are inclusive.
pub fn query(offset_min: i16) -> Query {
    Query {
        from_date: LocalDate::from_ymd(2026, 12, 1),
        through_date: LocalDate::from_ymd(2026, 12, 31),
        rule: CountRule::Heard30s,
        fallback_offset_min: offset_min,
    }
}

#[cfg(test)]
pub(crate) use tests::example_month;

#[cfg(test)]
mod tests {
    use super::query;
    use crate::nexus::account::DeviceId;
    use crate::nexus::events::lookback::{self, CountRule, LocalDate, Lookback, Query, Rank};
    use crate::nexus::events::plays::{PlayReader, RowOutcome, StoredRow};
    use crate::nexus::events::recap::{Credit, LocalTime, Row, StartFacts};
    use crate::nexus::events::{Began, EventId, Kind, Placed, PlayedFrom, Record, Sound, Stopped};
    use chrono::DateTime;
    use serde_json::json;

    #[test]
    fn december_query_stays_in_2026_in_january() {
        for now in ["2027-01-02T12:00:00+10:00", "2027-01-31T23:59:59-03:30"] {
            let viewer = DateTime::parse_from_rfc3339(now).unwrap();
            let offset = (viewer.offset().local_minus_utc() / 60) as i16;
            assert_eq!(
                serde_json::to_value(query(offset)).unwrap(),
                json!({
                    "from_date": "2026-12-01",
                    "through_date": "2026-12-31",
                    "rule": "heard_30s",
                    "fallback_offset_min": offset
                })
            );
        }
    }

    #[test]
    fn two_intervals_make_one_play_two_starts_do_not() {
        let mut reader = PlayReader::new();
        let at = brisbane("2026-12-01T07:42:00");
        compact(&mut reader, 1, at, lantern());
        compact(&mut reader, 2, at + 18_000, stop(1, 18_000));
        compact(&mut reader, 3, at + 20_000, Kind::Resume { start: id(1), position_ms: 18_000 });
        compact(&mut reader, 4, at + 32_000, stop_at(1, 12_000, 30_000));

        // Same song, but neither subsequent start reaches the threshold on its own.
        compact(&mut reader, 5, at + 60_000, lantern());
        compact(&mut reader, 6, at + 78_000, stop(5, 18_000));
        compact(&mut reader, 7, at + 90_000, lantern());
        compact(&mut reader, 8, at + 108_000, stop(7, 18_000));

        let answer = read(reader, query(600));
        assert_eq!(answer.starts, 3);
        assert_eq!(answer.plays, 1);
        assert_eq!(answer.heard_ms, 30_000);
        assert_eq!(answer.short_heard, 2);
        assert_eq!(answer.first_play.unwrap().started_at_ms, at);
    }

    #[test]
    fn only_the_local_start_places_a_play_in_december() {
        let mut reader = PlayReader::new();
        for (n, local) in [
            (1, "2026-11-30T23:59:50"),
            (3, "2026-12-31T23:59:50"),
            (5, "2027-01-01T00:01:00"),
        ] {
            detailed(
                &mut reader, 1, n, local, lantern(),
                credits("juniper", "Juniper Static", "glasswork"), 30_000,
            );
        }
        // A viewer west of UTC must still see the recorded Brisbane date.
        let answer = read(reader, query(-480));
        assert_eq!(answer.starts, 1);
        assert_eq!(answer.plays, 1);
        assert_eq!(answer.heard_ms, 30_000);
        let first = answer.first_play.unwrap();
        assert_eq!(first.started_at_ms, brisbane("2026-12-31T23:59:50"));
        assert_eq!(first.local_date.to_string(), "2026-12-31");
        assert_eq!((first.local_hour, first.local_minute), (23, 59));
    }

    #[test]
    fn first_crosses_midnight_and_arrives_late() {
        let with_midnight = || {
            let mut reader = shared_walk();
            detailed(
                &mut reader, 1, 10, "2026-12-31T23:59:50", lantern(),
                credits("juniper", "Juniper Static", "glasswork"), 30_000,
            );
            reader
        };
        let answer = read(with_midnight(), query(600));
        assert_eq!(answer.starts, 6);
        assert_eq!(answer.plays, 4);
        assert_eq!(answer.heard_ms, 150_000);
        assert_eq!(answer.days.len(), 3);
        assert_eq!(answer.days[2].date.to_string(), "2026-12-31");
        assert_eq!(answer.days[2].plays, 1);
        assert_eq!(answer.days[2].heard_ms, 30_000);
        assert_eq!(answer.by_hour_plays[23], 1);
        assert_eq!(answer.first_play.unwrap().title, "Glass Lantern");

        // Device two reconnects after New Year. Its local December start is still November in UTC.
        let mut reader = with_midnight();
        detailed(
            &mut reader, 2, 1, "2026-12-01T00:00:10",
            song("dawn", "Dawn Receiver", "Violet Sundial", "Ink Harbour", PlayedFrom::Queue),
            credits("violet", "Violet Sundial", "ink"), 30_000,
        );
        let refreshed = read(reader, query(600));
        assert_eq!(refreshed.starts, 7);
        assert_eq!(refreshed.plays, 5);
        assert_eq!(refreshed.heard_ms, 180_000);
        assert_eq!(refreshed.days.len(), 3);
        assert_eq!(refreshed.days[0].plays, 2);
        let first = refreshed.first_play.unwrap();
        assert_eq!(first.title, "Dawn Receiver");
        assert_eq!(first.started_at_ms, brisbane("2026-12-01T00:00:10"));
        assert_eq!(first.local_date.to_string(), "2026-12-01");
        assert!(!first.local_estimated);
    }

    #[test]
    fn mixed_forms_keep_unique_and_ambiguous_names_apart() {
        let mut reader = shared_walk();
        // One matching Juniper ID, but two pairs of IDs for Violet and Ink Harbour.
        let at = brisbane("2026-12-09T08:00:00");
        let old = song("old", "Sea Dial", "violet sundial", "INK HARBOUR", PlayedFrom::Queue);
        compact(&mut reader, 10, at, old);
        compact(&mut reader, 11, at + 30_000, stop(10, 30_000));
        detailed(
            &mut reader, 1, 12, "2026-12-09T08:01:00",
            song("new", "Sea Dial", "Violet Sundial", "Ink Harbour", PlayedFrom::Queue),
            credits("violet-2", "Violet Sundial", "ink-2"), 30_000,
        );
        let echo = song("echo", "Echo Reed", "JUNIPER STATIC", "glasswork", PlayedFrom::Queue);
        compact(&mut reader, 14, at + 120_000, echo);
        compact(&mut reader, 15, at + 150_000, stop(14, 30_000));

        let answer = read(reader, query(600));
        assert_eq!(answer.unique_artists, 4);
        assert_eq!(answer.unique_albums, 4);
        assert_eq!(ranks(&answer.artists), [
            ("juniper", "Juniper Static", "", "", 3, 105_000),
            ("violet", "Violet Sundial", "", "", 1, 45_000),
            ("violet-2", "Violet Sundial", "", "", 1, 30_000),
            ("", "violet sundial", "", "", 1, 30_000),
        ]);
        assert_eq!(ranks(&answer.albums), [
            ("glasswork", "Glasswork", "Juniper Static", "", 3, 105_000),
            ("", "INK HARBOUR", "violet sundial", "", 1, 30_000),
            ("ink", "Ink Harbour", "Violet Sundial", "", 1, 45_000),
            ("ink-2", "Ink Harbour", "Violet Sundial", "", 1, 30_000),
        ]);
    }

    #[test]
    fn shared_walk_checks_the_whole_month() {
        let january = DateTime::parse_from_rfc3339("2027-01-02T12:00:00+10:00").unwrap();
        let year = read(shared_walk(), lookback::query_for_period(2026, &january, CountRule::AllStarts));
        assert_eq!(year.starts, 5);
        assert_eq!(year.plays, 5);

        let answer = super::example_month();
        assert_eq!(answer.rule, CountRule::Heard30s);
        assert_eq!(answer.first_ms, Some(1_796_074_800_000));
        assert_eq!(answer.starts, 5);
        assert_eq!(answer.short_heard, 1);
        assert_eq!(answer.unknown_heard, 1);
        assert_eq!(answer.unreadable_rows_scanned, 0);
        assert_eq!(answer.plays, 3);
        assert_eq!(answer.heard_ms, 120_000);
        assert_eq!(answer.heard_ms / 60_000, 2);
        assert_eq!(answer.fallback_local_plays, 1);
        assert_eq!(answer.estimated_offset_min, Some(600));

        let first = answer.first_play.as_ref().unwrap();
        assert_eq!(first.song_id, "lantern");
        assert_eq!(first.title, "Glass Lantern");
        assert_eq!(first.artist, "Juniper Static");
        assert_eq!(first.album, "Glasswork");
        assert_eq!(first.started_at_ms, 1_796_074_920_000);
        assert_eq!(first.local_date, LocalDate::from_ymd(2026, 12, 1).unwrap());
        assert_eq!((first.local_hour, first.local_minute), (7, 42));
        assert!(first.local_estimated);

        assert_eq!(answer.unique_songs, 3);
        assert_eq!(answer.unique_artists, 2);
        assert_eq!(answer.unique_albums, 2);
        assert_eq!(answer.unique_playlists, 1);
        assert_eq!(answer.unique_genres, 1);
        assert_eq!(ranks(&answer.songs), [
            ("copper", "Copper Rain", "Juniper Static", "Glasswork", 1, 45_000),
            ("lantern", "Glass Lantern", "Juniper Static", "Glasswork", 1, 30_000),
            ("tidal", "Tidal Window", "Violet Sundial", "Ink Harbour", 1, 45_000),
        ]);
        assert_eq!(ranks(&answer.artists), [
            ("juniper", "Juniper Static", "", "", 2, 75_000),
            ("violet", "Violet Sundial", "", "", 1, 45_000),
        ]);
        assert_eq!(ranks(&answer.albums), [
            ("glasswork", "Glasswork", "Juniper Static", "", 2, 75_000),
            ("ink", "Ink Harbour", "Violet Sundial", "", 1, 45_000),
        ]);
        assert_eq!(ranks(&answer.playlists), [("night", "Night Drive", "", "", 1, 45_000)]);
        assert_eq!(ranks(&answer.genres), [("", "Indie Folk", "", "", 3, 120_000)]);

        assert_eq!(answer.days.len(), 2);
        assert_eq!(answer.days[0].date.to_string(), "2026-12-01");
        assert_eq!((answer.days[0].plays, answer.days[0].heard_ms), (1, 30_000));
        assert_eq!(answer.days[1].date.to_string(), "2026-12-08");
        assert_eq!((answer.days[1].plays, answer.days[1].heard_ms), (2, 90_000));
        assert_eq!(answer.by_weekday_plays, [0, 3, 0, 0, 0, 0, 0]);
        assert_eq!(answer.by_weekday_heard_ms, [0, 120_000, 0, 0, 0, 0, 0]);
        let mut counts = [0; 24];
        counts[7] = 1;
        counts[19] = 2;
        assert_eq!(answer.by_hour_plays, counts);
        let mut milliseconds = [0; 24];
        milliseconds[7] = 30_000;
        milliseconds[19] = 90_000;
        assert_eq!(answer.by_hour_heard_ms, milliseconds);
    }

    /// The five-start Brisbane account for shared December presentation tests.
    pub(crate) fn example_month() -> Lookback {
        read(shared_walk(), query(600))
    }

    fn shared_walk() -> PlayReader {
        let mut reader = PlayReader::new();
        let opener = brisbane("2026-12-01T07:40:00");
        compact(&mut reader, 1, opener, song("intro", "Paper Spark", "", "", PlayedFrom::Queue));
        compact(&mut reader, 2, opener + 8_000, stop(1, 8_000));
        let first = brisbane("2026-12-01T07:42:00");
        compact(&mut reader, 3, first, lantern());
        compact(&mut reader, 4, first + 30_000, stop(3, 30_000));
        let lost = song("lost", "Loose Thread", "", "", PlayedFrom::Queue);
        compact(&mut reader, 5, brisbane("2026-12-01T07:44:00"), lost);

        let night = PlayedFrom::Playlist { id: "night".into() };
        detailed(
            &mut reader, 1, 6, "2026-12-08T19:00:00",
            song("copper", "Copper Rain", "Juniper Static", "Glasswork", night),
            StartFacts {
                source_name: Some("Night Drive".into()),
                ..credits("juniper", "Juniper Static", "glasswork")
            },
            45_000,
        );
        detailed(
            &mut reader, 1, 8, "2026-12-08T19:02:00",
            song("tidal", "Tidal Window", "Violet Sundial", "Ink Harbour", PlayedFrom::Queue),
            credits("violet", "Violet Sundial", "ink"), 45_000,
        );
        reader
    }

    fn read(reader: PlayReader, query: Query) -> Lookback {
        let plays = reader.finish();
        let first_ms = plays.first().map(|p| p.started_at_ms);
        lookback::tally(&plays, query, first_ms, 0, None)
    }

    type RankFields<'a> = (&'a str, &'a str, &'a str, &'a str, u64, u64);

    fn ranks(rows: &[Rank]) -> Vec<RankFields<'_>> {
        rows.iter().map(|r| (
            r.key.as_str(), r.name.as_str(), r.detail.as_str(), r.album.as_str(), r.plays, r.heard_ms,
        )).collect()
    }

    fn brisbane(local: &str) -> u64 {
        DateTime::parse_from_rfc3339(&format!("{local}+10:00")).unwrap().timestamp_millis() as u64
    }

    fn id(n: u8) -> EventId {
        EventId::from_bytes([n; 16])
    }

    fn placed(n: u8, at: u64, kind: Kind) -> Placed {
        Record::new(id(n), at, kind).unwrap().place(u64::from(n)).unwrap()
    }

    fn compact(reader: &mut PlayReader, n: u8, at: u64, kind: Kind) {
        let line = String::from_utf8(placed(n, at, kind).line().unwrap()).unwrap();
        let row = StoredRow::compact(DeviceId::new(1).unwrap(), &line);
        assert_eq!(reader.observe(row), RowOutcome::Accepted);
    }

    fn detailed(
        reader: &mut PlayReader, device: u64, n: u8, local: &str,
        kind: Kind, facts: StartFacts, heard_ms: u32,
    ) {
        let device = DeviceId::new(device).unwrap();
        let at = brisbane(local);
        let start = Row::start(&placed(n, at, kind), facts).unwrap();
        let end = placed(n + 1, at + u64::from(heard_ms), stop(n, heard_ms));
        let end = Row::read(&end.line().unwrap()).unwrap();
        for row in [start, end] {
            let stored = StoredRow::recap(device, row.original(), None);
            assert_eq!(reader.observe(stored), RowOutcome::Accepted);
        }
    }

    fn credits(artist_id: &str, artist: &str, album_id: &str) -> StartFacts {
        StartFacts {
            local: LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) },
            artists: vec![Credit { id: Some(artist_id.into()), name: artist.into(), mbid: None }],
            album_id: Some(album_id.into()),
            ..StartFacts::default()
        }
    }

    fn lantern() -> Kind {
        song("lantern", "Glass Lantern", "Juniper Static", "Glasswork", PlayedFrom::Queue)
    }

    fn song(song_id: &str, title: &str, artist: &str, album: &str, from: PlayedFrom) -> Kind {
        Kind::Start {
            song_id: song_id.into(),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            genres: vec!["Indie Folk".into()],
            from,
            began: Began::PressedHere,
            sound: Sound::Streamed,
            position_ms: 0,
        }
    }

    fn stop(start: u8, heard_ms: u32) -> Kind {
        stop_at(start, heard_ms, heard_ms)
    }

    fn stop_at(start: u8, heard_ms: u32, position_ms: u32) -> Kind {
        Kind::Stop {
            start: id(start),
            position_ms: Some(position_ms),
            duration_ms: Some(180_000),
            heard_ms: Some(heard_ms),
            why: Stopped::Next,
        }
    }
}
