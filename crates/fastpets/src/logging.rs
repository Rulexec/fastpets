//! Logging (plan 07): `tracing-subscriber` with TWO layers —
//!
//! 1. a daily-rotating file at `~/Library/Logs/fastpets/fastpets.<date>`
//!    via `tracing-appender` (macOS per-user log location; the same dir
//!    the plan-07 LaunchAgent snippet points at),
//! 2. a stderr mirror.
//!
//! Both layers are filtered by config `[log] level` (default `info`).
//! `FASTPETS_PAINT_LOG=1` forces DEBUG (the plan-06 frame-counter
//! evidence tool; see also the `FASTPETS_DEBUG_SPRITE_RECT` QA flag in
//! the render crate).
//!
//! The file appender is the BLOCKING `RollingFileAppender`, deliberately
//! not wrapped in `non_blocking`: the Ctrl-C shutdown path calls
//! `std::process::exit(0)`, which would drop a worker thread's buffered
//! lines — with the blocking appender every emitted line is already on
//! disk by the time `exit` runs.
//!
//! Retention: rolling-daily keeps every dated file forever, so pruning
//! is done here, at startup: scan the log dir for `fastpets.<YYYY-MM-DD>`
//! files and delete the oldest beyond today + 7 days of history
//! ([`KEEP_DAYS`]). Filename dates are fixed-width `YYYY-MM-DD`, so
//! lexicographic order IS chronological order — no date parsing needed.

use std::io;
use std::path::{Path, PathBuf};

use tracing::level_filters::LevelFilter;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{Layer, fmt};

use crate::config::LogLevel;

/// Days of history to keep besides today's active file: 7.
pub const KEEP_DAYS: usize = 7;

/// Log filename prefix (`fastpets.2026-11-02`, …).
const FILE_PREFIX: &str = "fastpets.";

/// Initialize the global subscriber: stderr mirror + daily file (both at
/// `level`). Call ONCE per process, right after config load and before
/// anything logs. Failures are never fatal: without a usable log dir the
/// stderr layer still installs, and a second `init` (tests) is ignored.
pub fn init(level: LogLevel) {
    let filter = max_level_filter(level);

    let file_layer = log_dir().and_then(|dir| {
        let appender = build_appender(&dir)?;
        // Prune AFTER the appender created today's file, so "today" is
        // always present in the scan (see module docs).
        prune(&dir);
        Some(
            fmt::layer()
                .with_writer(appender)
                .with_ansi(false)
                .with_target(false)
                .with_filter(filter),
        )
    });
    if file_layer.is_none() {
        eprintln!(
            "fastpets: cannot open the log file under {} — continuing with stderr only",
            log_dir().map_or_else(|| "<no home>".to_owned(), |dir| dir.display().to_string())
        );
    }

    let stderr_layer = fmt::layer()
        .with_writer(io::stderr)
        .with_target(false)
        .with_filter(filter);

    let _ = tracing_subscriber::registry()
        .with(stderr_layer)
        .with(file_layer)
        .try_init();
}

/// The configured level as a `LevelFilter`, with the plan-06
/// `FASTPETS_PAINT_LOG=1` DEBUG override preserved.
fn max_level_filter(level: LogLevel) -> LevelFilter {
    if paint_log_requested() {
        return LevelFilter::DEBUG;
    }
    match level {
        LogLevel::Error => LevelFilter::ERROR,
        LogLevel::Warn => LevelFilter::WARN,
        LogLevel::Info => LevelFilter::INFO,
        LogLevel::Debug => LevelFilter::DEBUG,
    }
}

fn paint_log_requested() -> bool {
    std::env::var("FASTPETS_PAINT_LOG").is_ok_and(|value| value == "1")
}

/// `~/Library/Logs/fastpets/` (macOS per-user log convention).
fn log_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join("Library").join("Logs").join("fastpets"))
}

/// Build the blocking daily appender (`fastpets.<YYYY-MM-DD>` files);
/// `None` when the directory cannot be created/opened.
fn build_appender(dir: &Path) -> Option<RollingFileAppender> {
    RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("fastpets")
        .build(dir)
        .ok()
}

/// Delete the oldest dated log files beyond today + [`KEEP_DAYS`] days of
/// history. Returns the deleted paths (for tests/verification); a
/// missing/unreadable dir is a no-op, individual delete failures are
/// warned to stderr but never fatal.
pub fn prune(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dated: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            is_dated_log_name(&name).then_some(name)
        })
        .collect();
    // Fixed-width YYYY-MM-DD: descending lexical order = newest first.
    dated.sort_unstable_by(|a, b| b.cmp(a));

    let mut deleted = Vec::new();
    for name in dated.iter().skip(KEEP_DAYS + 1) {
        let path = dir.join(name);
        match std::fs::remove_file(&path) {
            Ok(()) => deleted.push(path),
            Err(err) => eprintln!("warning: cannot prune old log {}: {err}", path.display()),
        }
    }
    deleted
}

/// `fastpets.YYYY-MM-DD` (exactly): `fastpets.` + 4-2-2 ASCII digits
/// separated by dashes. Anything else (other prefixes, suffixes, short
/// months, directories) is not ours to delete.
fn is_dated_log_name(name: &str) -> bool {
    let Some(date) = name.strip_prefix(FILE_PREFIX) else {
        return false;
    };
    let bytes = date.as_bytes();
    bytes.len() == 10
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..].iter().all(u8::is_ascii_digit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn touch(dir: &Path, name: &str) {
        fs::write(dir.join(name), "line\n").unwrap();
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut found: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        found.sort();
        found
    }

    /// 9 fake `fastpets.2026-10-2X` files + today (2026-11-02) — the
    /// plan-07 verification scenario: pruning keeps today + the 7 newest
    /// fakes, deletes the 2 oldest.
    #[test]
    fn prune_keeps_today_plus_seven_days_of_history() {
        let dir = TempDir::new().unwrap();
        for day in 21..=29 {
            touch(dir.path(), &format!("fastpets.2026-10-{day}"));
        }
        touch(dir.path(), "fastpets.2026-11-02");

        let mut deleted = prune(dir.path());
        deleted.sort();

        assert_eq!(
            deleted,
            vec![
                dir.path().join("fastpets.2026-10-21"),
                dir.path().join("fastpets.2026-10-22"),
            ],
            "only the two oldest are deleted"
        );
        assert_eq!(
            names(dir.path()),
            vec![
                "fastpets.2026-10-23".to_owned(),
                "fastpets.2026-10-24".to_owned(),
                "fastpets.2026-10-25".to_owned(),
                "fastpets.2026-10-26".to_owned(),
                "fastpets.2026-10-27".to_owned(),
                "fastpets.2026-10-28".to_owned(),
                "fastpets.2026-10-29".to_owned(),
                "fastpets.2026-11-02".to_owned(),
            ],
            "7 newest + today remain"
        );
    }

    /// At or under the cap: nothing deleted.
    #[test]
    fn prune_is_a_noop_at_or_under_capacity() {
        let dir = TempDir::new().unwrap();
        let days: Vec<String> = (26..=29).map(|d| format!("fastpets.2026-10-{d}")).collect();
        for day in &days {
            touch(dir.path(), day);
        }
        touch(dir.path(), "fastpets.2026-11-02");
        assert!(prune(dir.path()).is_empty());
        assert_eq!(names(dir.path()).len(), days.len() + 1);
    }

    /// Foreign files (wrong prefix, suffixes, malformed dates) and
    /// directories are never touched; a missing dir is a silent no-op.
    #[test]
    fn prune_touches_only_our_dated_files() {
        let dir = TempDir::new().unwrap();
        for day in 15..=30 {
            touch(dir.path(), &format!("fastpets.2026-10-{day}"));
        }
        touch(dir.path(), "fastpets.2026-11-02");
        touch(dir.path(), "fastpets.log");
        touch(dir.path(), "fastpets.2026-11-02.1");
        touch(dir.path(), "other.2026-01-01");
        touch(dir.path(), "fastpets.2026-1-1");
        touch(dir.path(), "fastpets.20261102");
        fs::create_dir(dir.path().join("fastpets.2026-01-01")).unwrap();
        fs::create_dir(dir.path().join("fastpets.1999-12-31")).unwrap();

        let deleted = prune(dir.path());

        // 16 dated fakes + today = 17; keep 8 → 9 oldest deleted, and
        // every one of them is a plain fastpets.YYYY-MM-DD file.
        assert_eq!(deleted.len(), 9);
        assert!(
            deleted
                .iter()
                .all(|path| is_dated_log_name(path.file_name().unwrap().to_str().unwrap()))
        );
        // Foreign files and the two directories survive.
        let survivors = names(dir.path());
        for keep in [
            "fastpets.log",
            "fastpets.2026-11-02.1",
            "other.2026-01-01",
            "fastpets.2026-1-1",
            "fastpets.20261102",
            "fastpets.2026-01-01",
            "fastpets.1999-12-31",
            "fastpets.2026-11-02",
        ] {
            assert!(survivors.contains(&keep.to_owned()), "missing {keep}");
        }

        // Missing dir: no-op, no panic.
        assert!(prune(Path::new("/nonexistent/fastpets-logs")).is_empty());
    }

    /// The name filter, pinned exactly.
    #[test]
    fn dated_name_recognition() {
        assert!(is_dated_log_name("fastpets.2026-11-02"));
        assert!(is_dated_log_name("fastpets.1999-01-31"));
        assert!(!is_dated_log_name("fastpets.log"));
        assert!(!is_dated_log_name("fastpets.2026-11-02.log"));
        assert!(!is_dated_log_name("fastpets.2026-11-2"));
        assert!(!is_dated_log_name("fastpets.2026-110-2"));
        assert!(!is_dated_log_name("fastpets.20261102"));
        assert!(!is_dated_log_name("other.2026-11-02"));
        assert!(!is_dated_log_name("fastpets."));
        assert!(!is_dated_log_name("fastpets"));
    }

    /// The appender creates its `fastpets.<YYYY-MM-DD>` file eagerly at
    /// build time, in the given directory (pruning relies on today's file
    /// existing when it runs). Verified against a tempdir, not the user's
    /// real HOME; the name must match the pruning filter's pattern.
    #[test]
    fn appender_creates_today_file_eagerly_with_dated_name() {
        let dir = TempDir::new().unwrap();
        let appender = build_appender(dir.path()).expect("tempdir is a valid log dir");
        drop(appender);

        let files = names(dir.path());
        assert_eq!(files.len(), 1, "exactly one file created eagerly");
        assert!(
            is_dated_log_name(&files[0]),
            "appender file name {:?} must match the pruning filter",
            files[0]
        );
    }
}
