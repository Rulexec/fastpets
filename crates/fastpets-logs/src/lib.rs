//! fastpets-logs: the service log store (plan 12) — one append-only
//! text file per service under a data directory, a sidecar with the
//! last-read position per service, and the unread state that drives the
//! sidebar dots and the pet pill.
//!
//! Layout of this crate:
//!
//! - [`format`]: pure text conversion — the line grammar, UTC time
//!   stamps, entry parsing.
//! - `store` (private): [`ServiceLogStore`], thread-safe, one mutex.
//!
//! The crate does no windowing and no network, and never reads a clock
//! or a config file: time arrives as a parameter and the directory as a
//! constructor argument (the bin supplies both).

mod format;
mod store;

pub use format::{LogLine, encode_line, format_utc, parse_entries, parse_header, parse_utc};
pub use store::{
    LogService, SIDECAR_FILE, ServiceLogStore, UNREAD_SCAN_CAP_BYTES, VIEW_TAIL_BYTES,
};

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(env!("CARGO_PKG_NAME"), "fastpets-logs");
    }
}
