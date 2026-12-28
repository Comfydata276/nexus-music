//! Times a server sends, read; and how far a device's clock may be from the server's. (The library has
//! no clock: every time is handed in.)

use chrono::DateTime;

/// How far a device's clock may be from the server's and still be shared from, in seconds: which
/// choice was made last, and which queue is the newest, is only as good as the clocks it was
/// read from.
pub const CLOCK_SLACK: i64 = 5 * 60;

/// Reads a time as a Subsonic server writes it, e.g. "2024-03-09T10:15:00Z", in seconds
/// since 1970; 0 if it isn't one.
pub fn parse_time(text: &str) -> i64 {
    DateTime::parse_from_rfc3339(text).map(|time| time.timestamp()).unwrap_or(0)
}

/// Reads a time as a Subsonic server writes it, e.g. "2024-03-09T10:15:00.008Z", in
/// milliseconds since 1970; `None` if it isn't one.
pub fn parse_time_millis(text: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(text).ok().map(|time| time.timestamp_millis())
}

/// Reads a header's date, e.g. "Tue, 24 Nov 2026 09:15:00 GMT", in seconds since 1970; `None`
/// if it isn't one.
pub fn http_date(text: &str) -> Option<i64> {
    DateTime::parse_from_rfc2822(text.trim()).ok().map(|time| time.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_server_times() {
        assert_eq!(parse_time("1970-01-02T00:00:00Z"), 86400);
        assert_eq!(parse_time("1970-01-02T00:00:00.123456789Z"), 86400);
        assert_eq!(parse_time("1970-01-02T01:00:00+01:00"), 86400);
        assert_eq!(parse_time(""), 0);
        assert_eq!(parse_time("yesterday"), 0);
    }

    #[test]
    fn reads_server_times_in_milliseconds() {
        assert_eq!(parse_time_millis("1970-01-02T00:00:00Z"), Some(86_400_000));
        assert_eq!(parse_time_millis("1970-01-02T00:00:00.008Z"), Some(86_400_008));
        assert_eq!(parse_time_millis("1970-01-02T01:00:00.250+01:00"), Some(86_400_250));
        assert_eq!(parse_time_millis(""), None);
        assert_eq!(parse_time_millis("yesterday"), None);
    }

    #[test]
    fn reads_the_date_in_a_header() {
        assert_eq!(http_date("Fri, 02 Jan 1970 00:00:00 GMT"), Some(86400));
        assert_eq!(http_date(" Tue, 24 Nov 2026 09:15:00 GMT "), Some(1_795_511_700));
        assert_eq!(http_date(""), None);
        assert_eq!(http_date("soon"), None);
    }
}
