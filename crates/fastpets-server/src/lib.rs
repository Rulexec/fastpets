//! fastpets TCP server: line-delimited JSON over TCP (`fastpets-remote`
//! v1), std threads only — no async runtime (plan 04 decision).
//!
//! Architecture: one blocking accept thread + one short-lived handler
//! thread per connection, capped at [`MAX_CONCURRENT_CONNECTIONS`] by a
//! counting semaphore (over cap → immediate close). Per-peer-IP rolling
//! rate limit, SHA-256 token auth, 3 s idle read timeout, 10 s absolute
//! deadline, `TCP_NODELAY`. Time is injected ([`server::ClockFn`]) so tests
//! never sleep.
//!
//! The server never touches `fastpets-state`: pet effects go through the
//! [`PetBackend`] trait, implemented by the binary (headless stub now,
//! real state machine in plan 05).

mod auth;
mod bind;
pub mod events;
pub mod ratelimit;
mod semaphore;
mod server;

pub use auth::verify_token;
pub use bind::{BindError, validate_bind};
pub use events::{EVENT_LOG_CAP, EventLog, EventReader};
pub use ratelimit::{MAX_REQUESTS, PEER_CAP, RateLimiter, WINDOW_MS};
pub use server::{
    ClockFn, LOG_MAX_REQUESTS, LOG_METHOD, LOG_WINDOW_MS, MAX_CONCURRENT_CONNECTIONS, ServerConfig,
    ServerHandle, start, start_with_clock,
};

use fastpets_protocol::{
    EventsAck, LogAppendOutcome, LogsAppendParams, ReactOutcome, Reaction, SayOutcome,
    SessionsOutcome, SessionsParams, StatusInfo,
};

/// The seam between the server and the pet runtime. All methods are
/// synchronous and fast (the state machine applies under a mutex and
/// publishes a snapshot, plan 05) so handlers can respond immediately
/// with the real `shown`.
pub trait PetBackend: Send + Sync {
    /// Apply a reaction; returns whether it is visible.
    fn react(&self, reaction: Reaction) -> ReactOutcome;
    /// Show a message (optionally with a reaction); returns whether it is
    /// visible. The server, not the backend, is responsible for omitting
    /// `reaction` from the wire result when the request supplied none.
    fn say(&self, message: &str, reaction: Option<Reaction>) -> SayOutcome;
    /// Replace one provider's session set (plan 10); returns the mood
    /// and the counts over ALL providers after the apply.
    fn sessions(&self, params: SessionsParams) -> SessionsOutcome;
    /// Open the event stream for `events.subscribe` (plan 11): the ack
    /// cursor NOW, plus the reader the connection's stream loop drives.
    /// The backend's log is the single source — pushes land in it (the
    /// render-side double-click callback) and every subscriber reads it.
    fn events(&self, cursor: Option<u64>) -> (EventsAck, EventReader);
    /// The current snapshot for `status`.
    fn status(&self) -> StatusInfo;
    /// Store validated log entries of one service (plan 12). `Ok` carries
    /// how many entries were stored; `Err` answers `internal` on the wire.
    fn logs_append(&self, params: LogsAppendParams) -> Result<LogAppendOutcome, std::io::Error>;
}

/// Smoke test: crate identity is stable.
#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(env!("CARGO_PKG_NAME"), "fastpets-server");
    }
}
