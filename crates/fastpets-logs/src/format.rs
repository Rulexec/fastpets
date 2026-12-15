//! The service log file format (plan 12) — pure text conversion, no I/O.
//!
//! One file per service, one entry per line:
//!
//! ```text
//! 2026-12-06T10:11:12.345Z INFO  server listening on :8080
//! 2026-12-06T10:11:13.000Z ERROR boom
//!     at main.rs:42
//! ```
//!
//! The head of a line is `<time> SPACE <LEVEL> SPACE`: a 24-character
//! UTC time stamp with milliseconds, then the level padded to 5
//! characters so the message column lines up. A line that does not start
//! with such a head is a **continuation line**: the entry above it had a
//! message with `\n` in it (a stack trace is one message). The file stays
//! readable with `tail -f`, and the format needs no escaping because the
//! protocol rejects every control character except `\n` and `\t`.
//!
//! Time conversion uses the days-from-civil / civil-from-days algorithms
//! (Howard Hinnant, public domain) — the project adds no time crate.

use fastpets_protocol::{LogLevel, MAX_LOG_TS_MS};

/// The length of the time stamp at the head of a line
/// (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
const UTC_LEN: usize = 24;
/// Offset of the level token inside a line (after the time and a space).
const LEVEL_AT: usize = UTC_LEN + 1;
/// The level token width.
const LEVEL_LEN: usize = 5;
/// Offset of the message inside a line.
const MESSAGE_AT: usize = LEVEL_AT + LEVEL_LEN + 1;

/// One stored log entry, as read back from a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    /// Milliseconds since the Unix epoch.
    pub ts_ms: u64,
    pub level: LogLevel,
    /// The message, continuation lines included (separated by `\n`).
    pub text: String,
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ` for epoch milliseconds (UTC).
///
/// # Panics
///
/// Panics on `ms > `[`MAX_LOG_TS_MS`] (year 10000 has no fixed-width
/// representation here); the protocol validates the range.
pub fn format_utc(ms: u64) -> String {
    assert!(ms <= MAX_LOG_TS_MS, "time stamp out of range: {ms}");
    let secs = (ms / 1000) as i64;
    let millis = ms % 1000;
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60,
    )
}

/// The inverse of [`format_utc`]: `None` for any other shape, for an
/// impossible date, or for a time field out of range.
pub fn parse_utc(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    if bytes.len() != UTC_LEN {
        return None;
    }
    let digits = |range: std::ops::Range<usize>| -> Option<u64> {
        let mut value = 0u64;
        for &b in &bytes[range] {
            if !b.is_ascii_digit() {
                return None;
            }
            value = value * 10 + u64::from(b - b'0');
        }
        Some(value)
    };
    let expect = |at: usize, byte: u8| bytes.get(at) == Some(&byte);
    if !(expect(4, b'-')
        && expect(7, b'-')
        && expect(10, b'T')
        && expect(13, b':')
        && expect(16, b':')
        && expect(19, b'.')
        && expect(23, b'Z'))
    {
        return None;
    }
    let year = i64::try_from(digits(0..4)?).ok()?;
    let month = u32::try_from(digits(5..7)?).ok()?;
    let day = u32::try_from(digits(8..10)?).ok()?;
    let hour = digits(11..13)?;
    let minute = digits(14..16)?;
    let second = digits(17..19)?;
    let millis = digits(20..23)?;
    if hour >= 24 || minute >= 60 || second >= 60 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    // Round-trip the date: rejects month 0 / 13 and day 32 / April 31st.
    if civil_from_days(days) != (year, month, day) {
        return None;
    }
    let secs = days * 86_400 + i64::try_from(hour * 3600 + minute * 60 + second).ok()?;
    let ms = u64::try_from(secs).ok()? * 1000 + millis;
    (ms <= MAX_LOG_TS_MS).then_some(ms)
}

/// One file line for an entry (newline included).
pub fn encode_line(ts_ms: u64, level: LogLevel, message: &str) -> String {
    let mut line = String::with_capacity(MESSAGE_AT + message.len() + 1);
    line.push_str(&format_utc(ts_ms));
    line.push(' ');
    line.push_str(level.file_token());
    line.push(' ');
    line.push_str(message);
    line.push('\n');
    line
}

/// The time and level at the head of a line, when the line starts an
/// entry. A continuation line answers `None`.
pub fn parse_header(line: &str) -> Option<(u64, LogLevel)> {
    let bytes = line.as_bytes();
    if bytes.len() < MESSAGE_AT + 1 || bytes[UTC_LEN] != b' ' || bytes[MESSAGE_AT - 1] != b' ' {
        return None;
    }
    let ts_ms = parse_utc(&line[..UTC_LEN])?;
    let level = parse_level_token(&line[LEVEL_AT..LEVEL_AT + LEVEL_LEN])?;
    Some((ts_ms, level))
}

/// Parse complete entries out of file bytes, oldest first. Bytes after the
/// last newline are ignored (an interrupted write). Lines before the
/// first entry are ignored too — a tail read can start in the middle of
/// an entry, and that partial entry is not shown.
pub fn parse_entries(bytes: &[u8]) -> Vec<LogLine> {
    let complete = match bytes.iter().rposition(|b| *b == b'\n') {
        Some(end) => &bytes[..=end],
        None => return Vec::new(),
    };
    let text = String::from_utf8_lossy(complete);
    let mut entries: Vec<LogLine> = Vec::new();
    for line in text.lines() {
        match parse_header(line) {
            Some((ts_ms, level)) => entries.push(LogLine {
                ts_ms,
                level,
                text: line[MESSAGE_AT..].to_owned(),
            }),
            None => {
                if let Some(last) = entries.last_mut() {
                    last.text.push('\n');
                    last.text.push_str(line);
                }
            }
        }
    }
    entries
}

/// The worst unread kind over `entries` — `None` when there are none.
pub fn worst_kind(entries: &[LogLine]) -> Option<fastpets_protocol::UnreadKind> {
    entries
        .iter()
        .map(|entry| entry.level.unread_kind())
        .reduce(|a, b| a.worse(b))
}

fn parse_level_token(token: &str) -> Option<LogLevel> {
    LogLevel::ALL
        .iter()
        .find(|level| level.file_token() == token)
        .copied()
}

/// Days since 1970-01-01 → (year, month, day). `z >= 0` here (the epoch
/// upward); the negative branch stays for correctness.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    (
        y + i64::from(m <= 2),
        u32::try_from(m).unwrap_or(1),
        u32::try_from(d).unwrap_or(1),
    )
}

/// (year, month, day) → days since 1970-01-01.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = if month > 2 { month - 3 } else { month + 9 } as i64; // [0, 11]
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use fastpets_protocol::UnreadKind;

    #[test]
    fn format_utc_known_instants() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(format_utc(1), "1970-01-01T00:00:00.001Z");
        assert_eq!(format_utc(999), "1970-01-01T00:00:00.999Z");
        assert_eq!(format_utc(1_000), "1970-01-01T00:00:01.000Z");
        // Leap day 2024, end of day.
        assert_eq!(format_utc(1_709_251_199_999), "2024-02-29T23:59:59.999Z");
        // Year end / year start.
        assert_eq!(format_utc(1_767_225_599_999), "2025-12-31T23:59:59.999Z");
        assert_eq!(format_utc(1_767_225_600_000), "2026-01-01T00:00:00.000Z");
        // A plan example.
        assert_eq!(format_utc(1_796_551_872_345), "2026-12-06T10:11:12.345Z");
        // The protocol cap: end of year 9999.
        assert_eq!(format_utc(MAX_LOG_TS_MS), "9999-12-31T23:59:59.999Z");
    }

    #[test]
    fn parse_utc_round_trips_format_utc() {
        for ms in [
            0,
            1,
            999,
            1_709_251_199_999,
            1_767_225_600_000,
            1_796_551_872_345,
            MAX_LOG_TS_MS,
        ] {
            assert_eq!(parse_utc(&format_utc(ms)), Some(ms), "ms {ms}");
        }
        // Every day of 2024 (a leap year) round-trips: the civil math
        // agrees with itself across month lengths.
        let start = parse_utc("2024-01-01T00:00:00.000Z").unwrap();
        for day in 0..366 {
            let ms = start + day * 86_400_000;
            assert_eq!(parse_utc(&format_utc(ms)), Some(ms));
        }
    }

    #[test]
    fn parse_utc_rejects_other_shapes_and_impossible_dates() {
        assert_eq!(parse_utc("1970-01-01T00:00:00.000Z"), Some(0));
        for bad in [
            "",
            "1970-01-01T00:00:00.000",
            "1970-01-01 00:00:00.000Z",
            "1970-01-01T00:00:00,000Z",
            "1970/01/01T00:00:00.000Z",
            "1970-13-01T00:00:00.000Z", // month 13
            "1970-00-01T00:00:00.000Z", // month 0
            "1970-01-00T00:00:00.000Z", // day 0
            "1970-01-32T00:00:00.000Z", // day 32
            "2023-02-29T00:00:00.000Z", // no leap day in 2023
            "2024-02-30T00:00:00.000Z",
            "1970-04-31T00:00:00.000Z",
            "1970-01-01T24:00:00.000Z", // hour 24
            "1970-01-01T00:60:00.000Z",
            "1970-01-01T00:00:60.000Z", // leap second
            "1970-01-01T00:00:00.00aZ",
            "1x70-01-01T00:00:00.000Z",
            " 970-01-01T00:00:00.000Z",
            "10000-01-01T00:00:00.000Z", // over the cap
        ] {
            assert_eq!(parse_utc(bad), None, "text: {bad:?}");
        }
    }

    #[test]
    fn encode_line_uses_the_file_grammar() {
        assert_eq!(
            encode_line(1_796_551_872_345, LogLevel::Info, "hello"),
            "2026-12-06T10:11:12.345Z INFO  hello\n"
        );
        // Levels are padded to five characters.
        assert_eq!(
            encode_line(0, LogLevel::Error, "x"),
            "1970-01-01T00:00:00.000Z ERROR x\n"
        );
        // A multi-line message keeps its inner newlines verbatim.
        assert_eq!(
            encode_line(0, LogLevel::Warn, "boom\n  at a\n  at b"),
            "1970-01-01T00:00:00.000Z WARN  boom\n  at a\n  at b\n"
        );
    }

    #[test]
    fn parse_entries_reads_entries_and_continuation_lines() {
        let file = format!(
            "{}{}{}",
            encode_line(1_000, LogLevel::Info, "first"),
            encode_line(2_000, LogLevel::Error, "boom\n    at main.rs:42"),
            encode_line(3_000, LogLevel::Trace, "tab\there"),
        );
        assert_eq!(
            parse_entries(file.as_bytes()),
            vec![
                LogLine {
                    ts_ms: 1_000,
                    level: LogLevel::Info,
                    text: "first".to_owned(),
                },
                LogLine {
                    ts_ms: 2_000,
                    level: LogLevel::Error,
                    text: "boom\n    at main.rs:42".to_owned(),
                },
                LogLine {
                    ts_ms: 3_000,
                    level: LogLevel::Trace,
                    text: "tab\there".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn parse_entries_ignores_a_partial_last_line_and_leading_noise() {
        let first = encode_line(1_000, LogLevel::Info, "one");
        let second = encode_line(2_000, LogLevel::Warn, "two");
        // A tail read that starts inside an entry: the partial entry is
        // dropped, the complete one is kept.
        let tail = format!("    orphan continuation\n{second}");
        assert_eq!(
            parse_entries(tail.as_bytes()),
            vec![LogLine {
                ts_ms: 2_000,
                level: LogLevel::Warn,
                text: "two".to_owned(),
            }]
        );
        // An interrupted write: the last line has no newline.
        let cut = format!("{first}2026-12-06T10:11:12.345Z INFO  interru");
        assert_eq!(parse_entries(cut.as_bytes()).len(), 1);
        // Only an interrupted line → nothing.
        assert!(parse_entries(b"1970-01-01T00:00:00.000Z INFO  x").is_empty());
        assert!(parse_entries(b"").is_empty());
        // Blank lines between entries are skipped (no entry above them
        // after a drop; inside an entry they are continuation lines).
        assert!(parse_entries(b"\n\n").is_empty());
    }

    #[test]
    fn a_line_that_only_looks_like_a_time_is_not_a_header() {
        // Right time shape, wrong level token → a continuation line.
        assert!(parse_header("1970-01-01T00:00:00.000Z NOPE  x").is_none());
        // Lowercase level → not a header (the writer uppercases).
        assert!(parse_header("1970-01-01T00:00:00.000Z info  x").is_none());
        // Too short / missing spaces.
        assert!(parse_header("1970-01-01T00:00:00.000ZINFO x").is_none());
        assert!(parse_header("").is_none());
        assert_eq!(
            parse_header("1970-01-01T00:00:00.000Z INFO  x"),
            Some((0, LogLevel::Info))
        );
    }

    #[test]
    fn worst_kind_follows_severity() {
        let line = |level| LogLine {
            ts_ms: 0,
            level,
            text: String::new(),
        };
        assert_eq!(worst_kind(&[]), None);
        assert_eq!(
            worst_kind(&[line(LogLevel::Info), line(LogLevel::Trace)]),
            Some(UnreadKind::Plain)
        );
        assert_eq!(
            worst_kind(&[line(LogLevel::Error), line(LogLevel::Info)]),
            Some(UnreadKind::Error)
        );
        // Warn loses to error, in both orders.
        assert_eq!(
            worst_kind(&[line(LogLevel::Warn), line(LogLevel::Error)]),
            Some(UnreadKind::Error)
        );
        assert_eq!(
            worst_kind(&[line(LogLevel::Error), line(LogLevel::Warn)]),
            Some(UnreadKind::Error)
        );
        assert_eq!(worst_kind(&[line(LogLevel::Warn)]), Some(UnreadKind::Warn));
    }
}
