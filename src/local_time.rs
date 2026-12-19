//! Local calendar time for the desktop adapter. The machine's time zone can
//! be unavailable, including at app startup.

use chrono::{DateTime, FixedOffset, MappedLocalTime, NaiveDate, NaiveDateTime, Offset, TimeZone, Utc};
use std::io::Write;
use std::sync::Once;

use nexus_core::nexus::events::recap::LocalTime;

#[derive(Clone, Copy)]
enum At {
    Utc(NaiveDateTime),
    Wall(NaiveDateTime),
}

impl At {
    fn date(self) -> NaiveDateTime {
        match self { Self::Utc(date) | Self::Wall(date) => date }
    }
}

struct Found {
    offset: MappedLocalTime<FixedOffset>,
    name: Option<String>,
}

static WARNED: Once = Once::new();

fn find(at: At, name: bool) -> Option<Found> {
    // An unrepresentable date says nothing about the availability of the zone.
    #[cfg(any(windows, test))]
    if !(1601..=30827).contains(&chrono::Datelike::year(&at.date())) {
        return None;
    }
    #[cfg(test)]
    if let Some(found) = tests::ZONE_FAILURE.with_borrow(|injected| injected.as_ref().map(|probe|
        warn_if_missing(None, &probe.warned, || probe.lines.set(probe.lines.get() + 1))
    )) {
        return found;
    }
    warn_if_missing(platform::find(at, name), &WARNED, || {
        // Calendar sampling also runs at the write grant under the session
        // lock. The one fallback diagnostic must not do file I/O there.
        let _ = std::thread::Builder::new().name("local-time-log".into()).spawn(log_fallback);
    })
}

fn warn_if_missing(found: Option<Found>, warned: &Once, report: impl FnOnce()) -> Option<Found> {
    if found.is_none() {
        warned.call_once(report);
    }
    found
}

fn log_fallback() {
    let line = format!("{} Local time zone unavailable. Using UTC for display.\n", utc_now().to_rfc3339());
    let path = crate::config::Paths::new().crash_log.with_file_name("local-time.log");
    let saved = path.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_ok())
        && std::fs::OpenOptions::new().append(true).create(true).open(path)
            .and_then(|mut log| log.write_all(line.as_bytes())).is_ok();
    if !saved {
        let _ = std::io::stderr().lock().write_all(line.as_bytes());
    }
}

/// Keeps calendar boundaries in the actual zone for each date, including
/// DST transitions. An unavailable zone uses UTC. A real gap still has no
/// local instant and an overlap can still offer two.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Here;

impl TimeZone for Here {
    type Offset = FixedOffset;

    fn from_offset(_: &Self::Offset) -> Self { Self }

    fn offset_from_local_date(&self, day: &NaiveDate) -> MappedLocalTime<Self::Offset> {
        self.offset_from_local_datetime(&day.and_time(chrono::NaiveTime::MIN))
    }

    fn offset_from_local_datetime(&self, at: &NaiveDateTime) -> MappedLocalTime<Self::Offset> {
        find(At::Wall(*at), false).map_or(MappedLocalTime::Single(Utc.fix()), |found| found.offset)
    }

    fn offset_from_utc_date(&self, day: &NaiveDate) -> Self::Offset {
        self.offset_from_utc_datetime(&day.and_time(chrono::NaiveTime::MIN))
    }

    fn offset_from_utc_datetime(&self, at: &NaiveDateTime) -> Self::Offset {
        find(At::Utc(*at), false).and_then(|found| found.offset.single()).unwrap_or_else(|| Utc.fix())
    }
}

pub(crate) fn now() -> DateTime<Here> {
    utc_now().with_timezone(&Here)
}

fn utc_now() -> DateTime<Utc> {
    use std::time::{SystemTime, UNIX_EPOCH};
    let ms = match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(after) => i128::try_from(after.as_millis()).ok(),
        Err(before) => i128::try_from(before.duration().as_millis()).ok().map(|ms| -ms),
    };
    ms.and_then(|ms| i64::try_from(ms).ok()).and_then(DateTime::from_timestamp_millis)
        .unwrap_or(DateTime::UNIX_EPOCH)
}

/// The fallback is for display only. An unavailable zone contributes no
/// recording fact, including no offset of zero.
pub(crate) fn for_recap(at_ms: u64) -> LocalTime {
    let Some(at) = i64::try_from(at_ms).ok().and_then(DateTime::from_timestamp_millis) else {
        return LocalTime::default();
    };
    let Some(found) = find(At::Utc(at.naive_utc()), true) else {
        return LocalTime::default();
    };
    let offset_min = found.offset.single().and_then(|offset|
        i16::try_from(offset.local_minus_utc() / 60).ok()
    ).filter(|offset| (-840..=840).contains(offset));
    LocalTime { offset_min, zone: found.name }
}

// Check both candidate offsets against the UTC conversion. One candidate
// matches on an ordinary day, two at a fold, and neither in a DST gap.
#[cfg(any(windows, test))]
fn wall_offsets(
    at: NaiveDateTime, standard: FixedOffset, daylight: FixedOffset,
    utc_offset: impl Fn(NaiveDateTime) -> Option<FixedOffset>,
) -> Option<MappedLocalTime<FixedOffset>> {
    let matches = |offset| {
        let utc = at.checked_sub_offset(offset)?;
        Some(utc_offset(utc)? == offset)
    };
    let std_matches = matches(standard)?;
    let dst_matches = if standard == daylight { false } else { matches(daylight)? };
    Some(match (std_matches, dst_matches) {
        // A larger offset gives the earlier UTC instant.
        (true, true) if standard.local_minus_utc() > daylight.local_minus_utc() =>
            MappedLocalTime::Ambiguous(standard, daylight),
        (true, true) => MappedLocalTime::Ambiguous(daylight, standard),
        (true, false) => MappedLocalTime::Single(standard),
        (false, true) => MappedLocalTime::Single(daylight),
        (false, false) => MappedLocalTime::None,
    })
}

#[cfg(windows)]
mod platform {
    use super::*;
    use chrono::{Datelike, Timelike};
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::Time::{
        DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation, GetTimeZoneInformationForYear,
        SystemTimeToTzSpecificLocalTime, TIME_ZONE_INFORMATION,
    };

    fn utc_offset(at: NaiveDateTime, rules: &TIME_ZONE_INFORMATION) -> Option<FixedOffset> {
        let utc = SYSTEMTIME {
            wYear: at.year().try_into().ok()?, wMonth: at.month() as u16, wDay: at.day() as u16,
            wHour: at.hour() as u16, wMinute: at.minute() as u16, wSecond: at.second() as u16,
            ..Default::default()
        };
        let mut local = SYSTEMTIME::default();
        // The two structures live through the call. A failure leaves no result to read.
        if unsafe { SystemTimeToTzSpecificLocalTime(rules, &utc, &mut local) } == 0 {
            return None;
        }
        let local = NaiveDate::from_ymd_opt(local.wYear.into(), local.wMonth.into(), local.wDay.into())?
            .and_hms_opt(local.wHour.into(), local.wMinute.into(), local.wSecond.into())?;
        let seconds = local.and_utc().timestamp() - at.and_utc().timestamp();
        FixedOffset::east_opt(seconds.try_into().ok()?)
    }

    pub(super) fn find(at: At, with_name: bool) -> Option<Found> {
        let mut zone = DYNAMIC_TIME_ZONE_INFORMATION::default();
        // Windows fills the caller's structure on success.
        if unsafe { GetDynamicTimeZoneInformation(&mut zone) } == u32::MAX {
            return None;
        }
        from_zone(at, with_name, &zone, |year, rules| {
            // The current zone and caller's rule structure remain live through the call.
            unsafe { GetTimeZoneInformationForYear(year, &zone, rules) != 0 }
        })
    }

    fn from_zone(
        at: At, with_name: bool, zone: &DYNAMIC_TIME_ZONE_INFORMATION,
        yearly: impl FnOnce(u16, &mut TIME_ZONE_INFORMATION) -> bool,
    ) -> Option<Found> {
        let mut rules = TIME_ZONE_INFORMATION::default();
        if zone.TimeZoneKeyName[0] == 0 {
            // A custom zone has no history table. Windows still supplies its active rules.
            rules.Bias = zone.Bias;
            rules.StandardBias = zone.StandardBias;
            rules.StandardDate = zone.StandardDate;
            rules.DaylightBias = zone.DaylightBias;
            rules.DaylightDate = zone.DaylightDate;
        } else if !yearly(at.date().year().try_into().ok()?, &mut rules) {
            return None;
        }
        if zone.DynamicDaylightTimeDisabled {
            rules.StandardDate.wMonth = 0;
            rules.DaylightDate.wMonth = 0;
            rules.DaylightBias = rules.StandardBias;
        }
        let offset = match at {
            At::Utc(at) => MappedLocalTime::Single(utc_offset(at, &rules)?),
            At::Wall(at) => {
                let offset = |bias| FixedOffset::west_opt(rules.Bias.checked_add(bias)?.checked_mul(60)?);
                wall_offsets(at, offset(rules.StandardBias)?, offset(rules.DaylightBias)?, |utc| utc_offset(utc, &rules))?
            }
        };
        let name = if with_name {
            let name = &zone.TimeZoneKeyName;
            let end = name.iter().position(|unit| *unit == 0).unwrap_or(name.len());
            String::from_utf16(&name[..end]).ok().filter(|name| !name.is_empty())
                .map(|name| format!("Windows: {name}"))
        } else {
            None
        };
        Some(Found { offset, name })
    }

    #[cfg(test)]
    #[test]
    fn a_custom_windows_zone_has_an_offset_without_a_name_or_yearly_table() {
        let mut zone = DYNAMIC_TIME_ZONE_INFORMATION { Bias: -570, ..Default::default() };
        zone.StandardName[0] = u16::from(b'C');
        let utc = DateTime::from_timestamp(1_799_000_123, 0).unwrap().naive_utc();
        for query in [At::Utc(utc), At::Wall(utc)] {
            let found = from_zone(query, true, &zone, |_, _| false).unwrap();
            assert_eq!(found.offset.single().unwrap().local_minus_utc(), 570 * 60);
            assert_eq!(found.name, None);
        }
    }
}

#[cfg(unix)]
mod platform {
    use super::*;

    pub(super) fn find(at: At, _: bool) -> Option<Found> {
        let date = at.date();
        let stamp: libc::time_t = date.and_utc().timestamp().try_into().ok()?;
        let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
        // localtime_r returns null without initializing the caller's result on failure.
        if unsafe { libc::localtime_r(&stamp, local.as_mut_ptr()) }.is_null() {
            return None;
        }
        let local = unsafe { local.assume_init() };
        let offset = match at {
            At::Utc(_) => MappedLocalTime::Single(FixedOffset::east_opt(local.tm_gmtoff.try_into().ok()?)?),
            // This chrono method returns the mapping and does not unwrap it.
            At::Wall(at) => chrono::Local.offset_from_local_datetime(&at),
        };
        Some(Found { offset, name: None })
    }
}

#[cfg(not(any(windows, unix)))]
mod platform {
    use super::*;
    pub(super) fn find(_: At, _: bool) -> Option<Found> { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    pub(super) struct MissingZone {
        pub(super) warned: Once,
        pub(super) lines: std::cell::Cell<usize>,
    }

    thread_local! {
        pub(super) static ZONE_FAILURE: std::cell::RefCell<Option<MissingZone>> = const { std::cell::RefCell::new(None) };
    }

    #[test]
    fn missing_zone_uses_utc_for_dates_and_leaves_recap_unstamped() {
        ZONE_FAILURE.set(Some(MissingZone::default()));
        let utc = DateTime::from_timestamp(1_799_000_123, 0).unwrap();
        let shown = utc.with_timezone(&Here);
        assert_eq!(shown.offset().local_minus_utc(), 0);
        assert_eq!(shown.naive_local(), utc.naive_utc());
        assert_eq!(Here.from_local_datetime(&utc.naive_utc()).single().unwrap().timestamp(), utc.timestamp());
        let fields = for_recap(utc.timestamp_millis() as u64);
        assert_eq!((fields.offset_min, fields.zone), (None, None));
        assert_eq!(ZONE_FAILURE.take().unwrap().lines.get(), 1);
    }

    #[test]
    fn a_date_outside_the_windows_table_does_not_claim_the_zone_is_missing() {
        ZONE_FAILURE.set(Some(MissingZone::default()));
        for year in [1600, 30828] {
            let utc = NaiveDate::from_ymd_opt(year, 6, 1).unwrap().and_hms_opt(0, 0, 0).unwrap();
            assert_eq!(Here.offset_from_utc_datetime(&utc), Utc.fix());
        }
        assert_eq!(ZONE_FAILURE.take().unwrap().lines.get(), 0);
    }

    #[test]
    fn real_gaps_and_folds_are_distinct_from_a_failed_lookup() {
        let at = DateTime::from_timestamp(1_799_000_123, 0).unwrap().naive_utc();
        let standard = FixedOffset::east_opt(3600).unwrap();
        let daylight = FixedOffset::east_opt(7200).unwrap();
        let zone_change = at.checked_sub_offset(standard).unwrap() - chrono::TimeDelta::minutes(30);
        let ending_dst = |utc| Some(if utc < zone_change { daylight } else { standard });
        let starting_dst = |utc| Some(if utc < zone_change { standard } else { daylight });
        assert_eq!(wall_offsets(at, standard, daylight, ending_dst),
            Some(MappedLocalTime::Ambiguous(daylight, standard)));
        assert_eq!(wall_offsets(at, standard, daylight, starting_dst),
            Some(MappedLocalTime::None));
        assert_eq!(wall_offsets(at, standard, daylight, |_| None), None);
    }

    fn direct_chrono_local(source: &str) -> bool {
        let compact: String = source.chars().filter(|ch| !ch.is_whitespace()).collect();
        if ["chrono::Local", "chrono::offset::Local"].iter().any(|path| compact.contains(path)) {
            return true;
        }
        source.split(';').any(|statement| {
            let tokens: Vec<_> = statement.split(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == '*'))
                .filter(|word| !word.is_empty()).collect();
            let Some(import) = tokens.iter().rposition(|word| *word == "use" || *word == "extern") else { return false; };
            let tail = &tokens[import + 1..];
            let Some(chrono) = tail.iter().position(|word| *word == "chrono") else { return false; };
            let imported = &tail[chrono + 1..];
            imported.iter().any(|word| *word == "Local" || *word == "*") || imported.first() == Some(&"as")
        })
    }

    #[test]
    fn app_and_core_only_use_local_time_through_the_adapter() {
        fn check(dir: &std::path::Path, adapter: &std::path::Path) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    check(&path, adapter);
                } else if path.extension().is_some_and(|suffix| suffix == "rs") && path != adapter {
                    let source = std::fs::read_to_string(&path).unwrap();
                    assert!(!direct_chrono_local(&source), "Use the local-time adapter in {}", path.display());
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let adapter = root.join("src/local_time.rs");
        check(&root.join("src"), &adapter);
        check(&root.join("core/src"), &adapter);
        for direct in ["chrono :: Local::now()", "use chrono::{Utc, Local as Zone};",
            "use ::chrono::offset::Local;", "use chrono::*;", "use chrono as dates;"] {
            assert!(direct_chrono_local(direct), "{direct}");
        }
    }
}
