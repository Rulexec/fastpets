//! fastpets-remote v1: request/response types, staged validation, error
//! codes, result shapes, and the reaction enum (canonical home).
//!
//! Pure data + logic: no I/O, no threads, no clock — fully deterministic.
//! The wire contract lives in `plans/04-tcp-api-plan.md`; processing order
//! (parse → envelope → rate-limit → auth → method/params → dispatch) is
//! split across this crate's stages so the server can interleave its own
//! checks exactly where the plan requires.

mod error;
mod model;
mod reaction;
mod request;
mod response;

pub use error::ErrorCode;
pub use model::{
    EventKind, EventsAck, LogAppendOutcome, LogEntryWire, LogLevel, LogsAppendParams,
    ParseEventKindError, ParseLogLevelError, ParseSessionStatusError, PetEventWire, PetInfo,
    ReactOutcome, SayOutcome, SessionCounts, SessionReportWire, SessionStatus, SessionsOutcome,
    SessionsParams, StateInfo, StatusInfo, SubscribeParams, UnreadKind,
};
pub use reaction::{ALL_REACTIONS, ParseReactionError, Reaction};
pub use request::{
    Call, Envelope, MAX_ID_CHARS, MAX_LOG_ENTRIES, MAX_LOG_MESSAGE_CHARS, MAX_LOG_SERVICE_CHARS,
    MAX_LOG_TS_MS, MAX_MESSAGE_BYTES, MAX_MESSAGE_CHARS, MAX_PROVIDER_CHARS, MAX_SESSION_ID_CHARS,
    MAX_SESSIONS_PER_REPORT, MAX_TOKEN_CHARS, MIN_TOKEN_CHARS, PROTOCOL_NAME, PROTOCOL_VERSION,
    ParsedLine, RequestError, check_envelope, id_shape_ok, log_message_shape_ok, message_shape_ok,
    parse_call, parse_line, provider_shape_ok, service_shape_ok, session_id_shape_ok,
    token_shape_ok,
};
pub use response::{ErrorBody, Response};

/// Transport cap: request lines read and response lines written never
/// exceed this many bytes (newline excluded).
pub const MAX_LINE_BYTES: usize = 4096;
