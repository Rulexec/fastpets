//! Staged request validation for `fastpets-remote` v1.
//!
//! The server must interleave its own steps (rate limit, auth) between the
//! envelope checks and the method/params checks, so parsing is exposed as
//! three stages instead of one big function:
//!
//! 1. [`parse_line`] — JSON parse + id extraction for echoing.
//! 2. [`check_envelope`] — `protocol`, `version`, `id`, `token`, `method`
//!    structural checks (rate limit + auth run between 2 and 3, in the
//!    server).
//! 3. [`parse_call`] — method dispatch + params validation.
//!
//! Every [`RequestError`] carries the id to echo: the request's id string
//! verbatim whenever the line parsed as JSON (even if the id itself
//! violates the shape rules), `None` when the line did not parse or the id
//! was not a string.

use std::collections::HashSet;

use serde_json::Value;

use crate::error::ErrorCode;
use crate::model::{
    LogEntryWire, LogLevel, LogsAppendParams, SessionReportWire, SessionsParams, SubscribeParams,
};
use crate::reaction::Reaction;

/// The `protocol` discriminator this build speaks.
pub const PROTOCOL_NAME: &str = "fastpets-remote";
/// The only accepted `version`.
pub const PROTOCOL_VERSION: i64 = 1;

/// Request ids: 1..=120 chars.
pub const MAX_ID_CHARS: usize = 120;
/// Tokens: 43..=256 chars of `[A-Za-z0-9_-]`.
pub const MIN_TOKEN_CHARS: usize = 43;
pub const MAX_TOKEN_CHARS: usize = 256;
/// Messages: at most 160 chars …
pub const MAX_MESSAGE_CHARS: usize = 160;
/// … and at most 640 UTF-8 bytes (after trimming).
pub const MAX_MESSAGE_BYTES: usize = 640;
/// Session report providers: 1..=32 chars, no control characters.
pub const MAX_PROVIDER_CHARS: usize = 32;
/// Sessions per report: 0..=64.
pub const MAX_SESSIONS_PER_REPORT: usize = 64;
/// Session ids: 1..=64 chars, no control characters.
pub const MAX_SESSION_ID_CHARS: usize = 64;
/// Log service ids (plan 12): 1..=64 chars of `[A-Za-z0-9._-]`, first
/// char alphanumeric. The id is also the log file name stem.
pub const MAX_LOG_SERVICE_CHARS: usize = 64;
/// Entries per `logs.append` request.
pub const MAX_LOG_ENTRIES: usize = 64;
/// Log message: at most 2048 chars (the 4096-byte line cap bounds the
/// whole request anyway).
pub const MAX_LOG_MESSAGE_CHARS: usize = 2048;
/// Largest accepted `ts` (ms since the epoch): 9999-12-31T23:59:59.999Z.
pub const MAX_LOG_TS_MS: u64 = 253_402_300_799_999;

/// A validation failure at any stage, plus the id to echo in the error
/// response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestError {
    pub code: ErrorCode,
    /// The id to echo: verbatim request id string when the line parsed as
    /// JSON, `None` otherwise.
    pub id: Option<String>,
}

/// Stage 1 result: the parsed JSON value plus the id extracted for echoing
/// (any JSON string under `"id"`, verbatim, shape-checked only later).
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedLine {
    pub value: Value,
    /// `Some(id)` when the top-level value is an object with a string
    /// `id` field (verbatim, even if it violates the id shape rules).
    pub echo_id: Option<String>,
}

/// Stage 1: parse the line as JSON. Any parse failure →
/// [`ErrorCode::InvalidRequest`] with `id: None` (nothing to echo).
pub fn parse_line(line: &str) -> Result<ParsedLine, RequestError> {
    let value: Value = serde_json::from_str(line).map_err(|_| RequestError {
        code: ErrorCode::InvalidRequest,
        id: None,
    })?;
    let echo_id = value
        .as_object()
        .and_then(|obj| obj.get("id"))
        .and_then(|id| id.as_str())
        .map(str::to_owned);
    Ok(ParsedLine { value, echo_id })
}

/// Stage 2 result: the structurally valid envelope. `token` shape is NOT
/// checked here — charset/length violations are an AUTH failure
/// (`unauthorized`), not a params failure.
#[derive(Debug, Clone, PartialEq)]
pub struct Envelope {
    /// Validated request id (shape-checked, so safe to echo verbatim).
    pub id: String,
    pub token: String,
    pub method: String,
    /// `params` as received: `None` when absent, `Some(Null)` when JSON
    /// `null` (treated as absent by [`parse_call`]).
    pub params: Option<Value>,
}

/// Stage 2: envelope checks, in order: `protocol` (≠ `"fastpets-remote"` →
/// `invalid_request`) → `version` (missing → `invalid_request`, present but
/// ≠ integer `1` → `invalid_version`) → `id` (must be a shape-valid string;
/// violations → `invalid_request`, echoed verbatim) → `token`/`method`
/// (must be present strings). Unknown extra top-level keys are ignored.
pub fn check_envelope(parsed: &ParsedLine) -> Result<Envelope, RequestError> {
    let err = |code: ErrorCode| RequestError {
        code,
        id: parsed.echo_id.clone(),
    };
    let obj = parsed
        .value
        .as_object()
        .ok_or_else(|| err(ErrorCode::InvalidRequest))?;

    match obj.get("protocol") {
        Some(Value::String(s)) if s == PROTOCOL_NAME => {}
        _ => return Err(err(ErrorCode::InvalidRequest)),
    }
    match obj.get("version") {
        Some(Value::Number(n)) if n.as_i64() == Some(PROTOCOL_VERSION) => {}
        Some(_) => return Err(err(ErrorCode::InvalidVersion)),
        None => return Err(err(ErrorCode::InvalidRequest)),
    }
    let id = match obj.get("id") {
        Some(Value::String(s)) => s,
        _ => return Err(err(ErrorCode::InvalidRequest)),
    };
    if !id_shape_ok(id) {
        return Err(err(ErrorCode::InvalidRequest));
    }
    let token = match obj.get("token") {
        Some(Value::String(s)) => s.clone(),
        _ => return Err(err(ErrorCode::InvalidRequest)),
    };
    let method = match obj.get("method") {
        Some(Value::String(s)) => s.clone(),
        _ => return Err(err(ErrorCode::InvalidRequest)),
    };
    Ok(Envelope {
        id: id.clone(),
        token,
        method,
        params: obj.get("params").cloned(),
    })
}

/// Stage 3 result: a validated call, ready to dispatch.
#[derive(Debug, Clone, PartialEq)]
pub enum Call {
    Status,
    React(Reaction),
    Say {
        message: String,
        reaction: Option<Reaction>,
    },
    Sessions(SessionsParams),
    EventsSubscribe(SubscribeParams),
    LogsAppend(LogsAppendParams),
}

/// Stage 3: method dispatch + params validation. Unknown methods →
/// `unknown_method`; any params problem → `invalid_params`.
pub fn parse_call(envelope: &Envelope) -> Result<Call, RequestError> {
    let err = |code: ErrorCode| RequestError {
        code,
        id: Some(envelope.id.clone()),
    };
    // Normalize: absent and JSON `null` params are the same thing.
    let params = envelope.params.as_ref().filter(|p| !p.is_null());
    match envelope.method.as_str() {
        "status" => match params {
            None => Ok(Call::Status),
            Some(Value::Object(map)) if map.is_empty() => Ok(Call::Status),
            _ => Err(err(ErrorCode::InvalidParams)),
        },
        "pet.react" => {
            let reaction = react_params(params).ok_or_else(|| err(ErrorCode::InvalidParams))?;
            Ok(Call::React(reaction))
        }
        "pet.say" => {
            let (message, reaction) =
                say_params(params).ok_or_else(|| err(ErrorCode::InvalidParams))?;
            Ok(Call::Say { message, reaction })
        }
        "sessions.report" => {
            let params = sessions_params(params).ok_or_else(|| err(ErrorCode::InvalidParams))?;
            Ok(Call::Sessions(params))
        }
        "events.subscribe" => {
            let params =
                events_subscribe_params(params).ok_or_else(|| err(ErrorCode::InvalidParams))?;
            Ok(Call::EventsSubscribe(params))
        }
        "logs.append" => {
            let params = logs_append_params(params).ok_or_else(|| err(ErrorCode::InvalidParams))?;
            Ok(Call::LogsAppend(params))
        }
        _ => Err(err(ErrorCode::UnknownMethod)),
    }
}

/// `pet.react` params: exactly `{"reaction": "<one of the 11>"}`.
fn react_params(params: Option<&Value>) -> Option<Reaction> {
    let obj = params?.as_object()?;
    if obj.len() != 1 {
        return None;
    }
    let reaction = obj.get("reaction")?.as_str()?;
    reaction.parse().ok()
}

/// `pet.say` params: `{"message": ..., "reaction": ...?}` with `message`
/// required, both keys known, message shape-valid. Returns the trimmed
/// message and the optional reaction.
fn say_params(params: Option<&Value>) -> Option<(String, Option<Reaction>)> {
    let obj = params?.as_object()?;
    if !obj.contains_key("message") || obj.keys().any(|key| key != "message" && key != "reaction") {
        return None;
    }
    let message = obj.get("message")?.as_str()?;
    if !message_shape_ok(message) {
        return None;
    }
    let reaction = match obj.get("reaction") {
        None => None,
        Some(value) => Some(value.as_str()?.parse().ok()?),
    };
    Some((message.trim().to_owned(), reaction))
}

/// `sessions.report` params: exactly `{"provider": ..., "sessions": ...}`
/// with a shape-valid provider, 0..=64 session objects of exactly
/// `{id, status}` (no name field — names stay client-side), shape-valid
/// unique ids, and statuses from the four-value vocabulary.
fn sessions_params(params: Option<&Value>) -> Option<SessionsParams> {
    let obj = params?.as_object()?;
    if obj.len() != 2 || !obj.contains_key("provider") || !obj.contains_key("sessions") {
        return None;
    }
    let provider = obj.get("provider")?.as_str()?;
    if !provider_shape_ok(provider) {
        return None;
    }
    let arr = obj.get("sessions")?.as_array()?;
    if arr.len() > MAX_SESSIONS_PER_REPORT {
        return None;
    }
    let mut sessions = Vec::with_capacity(arr.len());
    let mut seen: HashSet<String> = HashSet::with_capacity(arr.len());
    for entry in arr {
        let entry = entry.as_object()?;
        if entry.len() != 2 {
            return None; // exactly id + status; a `name` key is rejected
        }
        let id = entry.get("id")?.as_str()?;
        if !session_id_shape_ok(id) || !seen.insert(id.to_owned()) {
            return None;
        }
        let status = entry.get("status")?.as_str()?.parse().ok()?;
        sessions.push(SessionReportWire {
            id: id.to_owned(),
            status,
        });
    }
    Some(SessionsParams {
        provider: provider.to_owned(),
        sessions,
    })
}

/// `events.subscribe` params: `{}` / absent / `null` (from now), or
/// exactly `{"cursor": <integer ≥ 0>}` (replay after that seq). Floats,
/// negative numbers, strings, booleans, and unknown keys → `None`
/// (→ `invalid_params`). A JSON `null` cursor counts as absent, like a
/// `null` params object.
fn events_subscribe_params(params: Option<&Value>) -> Option<SubscribeParams> {
    // Normalize: absent and JSON `null` params are the same thing — a
    // subscriber without a cursor starts from now.
    let params = match params {
        None | Some(Value::Null) => return Some(SubscribeParams { cursor: None }),
        Some(value) => value,
    };
    let obj = params.as_object()?;
    if obj.is_empty() {
        return Some(SubscribeParams { cursor: None });
    }
    if obj.len() != 1 || !obj.contains_key("cursor") {
        return None;
    }
    // as_u64 answers only for JSON numbers without fraction that fit u64:
    // 41.5, -1, and "41" all fail here.
    let cursor = match obj.get("cursor")? {
        Value::Null => None,
        value => Some(value.as_u64()?),
    };
    Some(SubscribeParams { cursor })
}

/// `logs.append` params (plan 12): exactly `{"service": …, "entries":
/// […]}`. Each entry is exactly `{level, message}` plus the optional
/// `ts` (integer ms since the epoch within range; JSON `null` counts as
/// absent). Service id and message shapes are validated here so the
/// store can trust what it receives.
fn logs_append_params(params: Option<&Value>) -> Option<LogsAppendParams> {
    let obj = params?.as_object()?;
    if obj.len() != 2 || !obj.contains_key("service") || !obj.contains_key("entries") {
        return None;
    }
    let service = obj.get("service")?.as_str()?;
    if !service_shape_ok(service) {
        return None;
    }
    let arr = obj.get("entries")?.as_array()?;
    if arr.is_empty() || arr.len() > MAX_LOG_ENTRIES {
        return None;
    }
    let mut entries = Vec::with_capacity(arr.len());
    for entry in arr {
        let entry = entry.as_object()?;
        if !entry.contains_key("level")
            || !entry.contains_key("message")
            || entry
                .keys()
                .any(|key| key != "level" && key != "message" && key != "ts")
        {
            return None;
        }
        let level: LogLevel = entry.get("level")?.as_str()?.parse().ok()?;
        let message = entry.get("message")?.as_str()?;
        if !log_message_shape_ok(message) {
            return None;
        }
        let ts = match entry.get("ts") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let ts = value.as_u64()?;
                if ts > MAX_LOG_TS_MS {
                    return None;
                }
                Some(ts)
            }
        };
        entries.push(LogEntryWire {
            level,
            message: message.to_owned(),
            ts,
        });
    }
    Some(LogsAppendParams {
        service: service.to_owned(),
        entries,
    })
}

/// Service id shape (plan 12): 1..=64 chars of `[A-Za-z0-9._-]`, the
/// first char ASCII alphanumeric. The id becomes `<id>.log` on disk, so
/// `/` and a leading dot are impossible by construction.
pub fn service_shape_ok(service: &str) -> bool {
    let bytes = service.as_bytes();
    let Some(first) = bytes.first().copied() else {
        return false;
    };
    (1..=MAX_LOG_SERVICE_CHARS).contains(&bytes.len())
        && first.is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'.' || *b == b'-' || *b == b'_')
}

/// Log message shape (plan 12): 1..=2048 chars; `\n` and `\t` are the
/// only permitted control characters (a stack trace is one message), all
/// others below 0x20 and 0x7f are rejected.
pub fn log_message_shape_ok(message: &str) -> bool {
    (1..=MAX_LOG_MESSAGE_CHARS).contains(&message.chars().count())
        && !message.chars().any(|c| {
            let c = u32::from(c);
            (c < 0x20 && c != '\n' as u32 && c != '\t' as u32) || c == 0x7f
        })
}

/// Id shape: 1..=120 chars, no `\0`, `\r`, `\n`.
pub fn id_shape_ok(id: &str) -> bool {
    let chars = id.chars().count();
    (1..=MAX_ID_CHARS).contains(&chars) && !id.chars().any(|c| c == '\0' || c == '\r' || c == '\n')
}

/// Provider shape: 1..=32 chars, no control characters (same control
/// definition as messages).
pub fn provider_shape_ok(provider: &str) -> bool {
    let chars = provider.chars().count();
    (1..=MAX_PROVIDER_CHARS).contains(&chars) && !has_control_chars(provider)
}

/// Session id shape: 1..=64 chars, no control characters.
pub fn session_id_shape_ok(id: &str) -> bool {
    let chars = id.chars().count();
    (1..=MAX_SESSION_ID_CHARS).contains(&chars) && !has_control_chars(id)
}

/// Any Unicode scalar below 0x20 or the 0x7f DEL.
fn has_control_chars(text: &str) -> bool {
    text.chars().any(|c| {
        let c = u32::from(c);
        c < 0x20 || c == 0x7f
    })
}

/// Token shape: 43..=256 chars of `[A-Za-z0-9_-]`. Shape violations are an
/// AUTH failure (`unauthorized`), never `invalid_params`.
pub fn token_shape_ok(token: &str) -> bool {
    let chars = token.chars().count();
    (MIN_TOKEN_CHARS..=MAX_TOKEN_CHARS).contains(&chars)
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Message shape: no control characters anywhere in the RAW text (checked
/// before trimming, so a stray `\t` cannot hide in padding), then 1..=160
/// chars and ≤ 640 UTF-8 bytes after trimming.
pub fn message_shape_ok(message: &str) -> bool {
    if message.chars().any(|c| {
        let c = u32::from(c);
        c < 0x20 || c == 0x7f
    }) {
        return false;
    }
    let trimmed = message.trim();
    (1..=MAX_MESSAGE_CHARS).contains(&trimmed.chars().count()) && trimmed.len() <= MAX_MESSAGE_BYTES
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{SessionReportWire, SessionStatus};

    /// A minimal valid request body as JSON text, with holes to fill.
    /// `extras` (e.g. `,"params":{}`) is appended before the closing brace.
    fn request_text(extras: &str) -> String {
        let mut text = String::from(
            r#"{"id":"req-1","protocol":"fastpets-remote","version":1,"token":"tOKen-0123456789abcdefghijklmnopqrstuv","method":"status""#,
        );
        text.push_str(extras);
        text.push('}');
        text
    }

    fn parsed(text: &str) -> ParsedLine {
        parse_line(text).unwrap_or_else(|e| panic!("should parse: {e:?} for {text}"))
    }

    fn envelope_ok(text: &str) -> Envelope {
        check_envelope(&parsed(text)).unwrap_or_else(|e| panic!("envelope should pass: {e:?}"))
    }

    #[test]
    fn parse_line_accepts_valid_request_and_extracts_id() {
        let parsed = parsed(&request_text(""));
        assert_eq!(parsed.echo_id.as_deref(), Some("req-1"));
        assert!(parsed.value.is_object());
    }

    #[test]
    fn parse_line_rejects_garbage_with_null_id() {
        for garbage in ["not json", "{", r#"{"id":"x""#, "", "\x01"] {
            let err = parse_line(garbage).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidRequest);
            assert_eq!(err.id, None, "garbage: {garbage:?}");
        }
    }

    #[test]
    fn parse_line_accepts_any_json_but_extracts_id_only_from_string() {
        // Valid JSON that is not an object still parses at stage 1; the
        // envelope stage rejects it. Id echo: null for all of these.
        for text in [r#""hello""#, "[1,2]", "null", "123", "true"] {
            let parsed = parsed(text);
            assert_eq!(parsed.echo_id, None, "text: {text}");
            assert!(check_envelope(&parsed).is_err());
        }
    }

    #[test]
    fn id_echo_is_verbatim_string_or_null() {
        // Non-string ids extract no echo.
        for id in [r#"42"#, r#"null"#, r#"true"#, r#"["a"]"#, r#"{"x":1}"#] {
            let text = request_text("").replacen(r#""req-1""#, id, 1);
            let parsed = parsed(&text);
            assert_eq!(parsed.echo_id, None, "id: {id}");
        }
        // String ids extract verbatim, even malformed ones.
        let text = request_text("").replacen(r#""req-1""#, &format!(r#""{}""#, "a".repeat(500)), 1);
        assert_eq!(parsed(&text).echo_id.as_deref().map(str::len), Some(500));
    }

    #[test]
    fn envelope_accepts_valid_request_and_ignores_extra_top_level_keys() {
        let env = envelope_ok(&request_text(
            r#","params":{},"future":{"nested":true},"extra":1"#,
        ));
        assert_eq!(env.id, "req-1");
        assert_eq!(env.token, "tOKen-0123456789abcdefghijklmnopqrstuv");
        assert_eq!(env.method, "status");
        assert_eq!(env.params, Some(serde_json::json!({})));
    }

    #[test]
    fn envelope_rejects_wrong_or_missing_protocol() {
        for (protocol, code) in [
            (r#""openpets-ipc""#, ErrorCode::InvalidRequest),
            (r#"2"#, ErrorCode::InvalidRequest),
            (r#"null"#, ErrorCode::InvalidRequest),
        ] {
            let text = request_text("").replacen(r#""fastpets-remote""#, protocol, 1);
            let err = check_envelope(&parsed(&text)).unwrap_err();
            assert_eq!(err.code, code, "protocol: {protocol}");
            assert_eq!(err.id.as_deref(), Some("req-1")); // id still echoed
        }
        let missing = r#"{"id":"req-1","version":1,"token":"x","method":"status"}"#;
        let err = check_envelope(&parsed(missing)).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest);
    }

    #[test]
    fn envelope_rejects_wrong_version_with_invalid_version_and_echo() {
        for version in [
            r#"2"#, r#"0"#, r#"-1"#, r#""1""#, r#"1.0"#, r#"null"#, r#"true"#,
        ] {
            let text =
                request_text("").replacen(r#""version":1"#, &format!(r#""version":{version}"#), 1);
            let err = check_envelope(&parsed(&text))
                .err()
                .unwrap_or_else(|| panic!("version {version} should be rejected"));
            assert_eq!(err.code, ErrorCode::InvalidVersion, "version: {version}");
            assert_eq!(err.id.as_deref(), Some("req-1"));
        }
    }

    #[test]
    fn envelope_rejects_missing_version_as_invalid_request() {
        let text = r#"{"id":"req-1","protocol":"fastpets-remote","token":"t","method":"status"}"#;
        let err = check_envelope(&parsed(text)).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest);
    }

    #[test]
    fn malformed_id_is_invalid_request_but_echoed_verbatim() {
        for id in [
            format!(r#""{}""#, "x".repeat(MAX_ID_CHARS + 1)), // too long
            r#""""#.to_string(),                              // empty
            r#""a\nb""#.to_string(),                          // escaped newline
            r#""a\rb""#.to_string(),                          // escaped CR
            r#""a\u0000b""#.to_string(),                      // NUL
        ] {
            let text = request_text("").replacen(r#""req-1""#, &id, 1);
            let parsed = parsed(&text);
            let err = check_envelope(&parsed).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidRequest, "id: {id}");
            // Echo is the parsed string, verbatim.
            let expected = serde_json::from_str::<Value>(&id)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned();
            assert_eq!(err.id, Some(expected));
        }
    }

    #[test]
    fn missing_or_non_string_id_is_invalid_request_with_null_echo() {
        for id in ["null", "42", r#"["a"]"#] {
            let text = request_text("").replacen(r#""req-1""#, id, 1);
            let err = check_envelope(&parsed(&text)).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidRequest, "id: {id}");
            assert_eq!(err.id, None);
        }
        let missing = r#"{"protocol":"fastpets-remote","version":1,"token":"t","method":"status"}"#;
        let err = check_envelope(&parsed(missing)).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest);
        assert_eq!(err.id, None);
    }

    #[test]
    fn missing_or_non_string_token_and_method_are_invalid_request() {
        for mangled in [
            request_text("").replacen(r#""token""#, "\"token-x\"", 1),
            request_text("").replacen(r#""method":"status""#, "\"method\":7", 1),
        ] {
            let err = check_envelope(&parsed(&mangled)).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidRequest, "mangled: {mangled}");
            assert_eq!(err.id.as_deref(), Some("req-1"));
        }
    }

    #[test]
    fn token_shape_rules() {
        assert!(token_shape_ok(&"a".repeat(43)));
        assert!(token_shape_ok(&"-_A09z".repeat(20)));
        assert!(!token_shape_ok(&"a".repeat(42)), "too short");
        assert!(!token_shape_ok(&"a".repeat(257)), "too long");
        assert!(!token_shape_ok(&format!("{}=", "a".repeat(42))), "bad char");
        assert!(
            !token_shape_ok(&format!("{}é", "a".repeat(42))),
            "non-ascii"
        );
    }

    #[test]
    fn id_shape_rules() {
        assert!(id_shape_ok("a"));
        assert!(id_shape_ok(&"a".repeat(MAX_ID_CHARS)));
        assert!(!id_shape_ok(&"a".repeat(MAX_ID_CHARS + 1)));
        assert!(!id_shape_ok(""));
        assert!(!id_shape_ok("a\nb"));
        assert!(!id_shape_ok("a\rb"));
        assert!(!id_shape_ok("a\0b"));
        assert!(id_shape_ok("user@host:path (ok)")); // any other chars fine
    }

    #[test]
    fn status_params_accept_absent_null_and_empty_object() {
        for params in [None, Some(r#""params":null"#), Some(r#""params":{}"#)] {
            let text = match params {
                None => request_text(""),
                Some(p) => request_text(&format!(",{p}")),
            };
            let env = envelope_ok(&text);
            let call = parse_call(&env).unwrap();
            assert_eq!(call, Call::Status);
        }
    }

    #[test]
    fn status_params_reject_anything_else() {
        for params in [r#"{"foo":1}"#, r#""x""#, "[]", "5"] {
            let text = request_text(&format!(r#","params":{params}"#));
            let env = envelope_ok(&text);
            let err = parse_call(&env).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidParams, "params: {params}");
            assert_eq!(err.id.as_deref(), Some("req-1"));
        }
    }

    #[test]
    fn react_params_happy_and_rejections() {
        let call = |params: &str| {
            let text = request_text(&format!(r#","method":"pet.react","params":{params}"#));
            parse_call(&envelope_ok(&text))
        };
        assert_eq!(
            call(r#"{"reaction":"working"}"#).unwrap(),
            Call::React(Reaction::Working)
        );
        for bad in [
            r#"{"reaction":"Working"}"#,
            r#"{"reaction":"dance"}"#,
            r#"{"reaction":1}"#,
            r#"{"reaction":"working","extra":1}"#, // unknown key
            r#"{"reaction":"working","reaction2":"x"}"#,
            r#"{"reactoin":"working"}"#, // typo'd key
            "{}",
            r#"[]"#,
            r#""x""#,
        ] {
            let err = call(bad).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidParams, "params: {bad}");
        }
        // Absent params: reaction is required.
        let text = request_text(r#","method":"pet.react""#);
        let err = parse_call(&envelope_ok(&text)).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidParams);
    }

    #[test]
    fn say_params_happy_paths() {
        let say = |params: &str| {
            let text = request_text(&format!(r#","method":"pet.say","params":{params}"#));
            parse_call(&envelope_ok(&text))
        };
        assert_eq!(
            say(r#"{"message":"deploy finished!","reaction":"working"}"#).unwrap(),
            Call::Say {
                message: "deploy finished!".to_owned(),
                reaction: Some(Reaction::Working)
            }
        );
        assert_eq!(
            say(r#"{"message":"user@host:path is legal"}"#).unwrap(),
            Call::Say {
                message: "user@host:path is legal".to_owned(),
                reaction: None
            }
        );
        // Message is trimmed before storage.
        assert_eq!(
            say(r#"{"message":"  hello  "}"#).unwrap(),
            Call::Say {
                message: "hello".to_owned(),
                reaction: None
            }
        );
    }

    #[test]
    fn say_params_rejections() {
        let say = |params: &str| {
            let text = request_text(&format!(r#","method":"pet.say","params":{params}"#));
            parse_call(&envelope_ok(&text))
        };
        for bad in [
            r#"{"message":"hi","extra":1}"#,
            r#"{"message":"hi","reactoin":"working"}"#,
            r#"{"message":7}"#,
            r#"{"message":"hi","reaction":"dance"}"#,
            "{}",
            r#""x""#,
        ] {
            let err = say(bad).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidParams, "params: {bad}");
        }
        let text = request_text(r#","method":"pet.say""#);
        assert_eq!(
            parse_call(&envelope_ok(&text)).unwrap_err().code,
            ErrorCode::InvalidParams
        );
    }

    #[test]
    fn message_control_chars_rejected_anywhere() {
        for message in [
            "a\u{0}b",
            "a\u{1f}b",
            "a\u{7f}b",
            "\ttab",
            "tab\t",
            "line\nbreak",
            "cr\r",
        ] {
            assert!(!message_shape_ok(message), "message: {message:?}");
        }
        assert!(message_shape_ok("plain text with spaces"));
        assert!(message_shape_ok("unicode → ✓ 漢字 🎉"));
    }

    #[test]
    fn message_length_char_vs_byte() {
        let emoji = "😀".to_string(); // 4 UTF-8 bytes, 1 char
        assert_eq!(emoji.len(), 4);
        // 160 chars × 4 bytes = 640 bytes: at both caps, allowed.
        assert!(message_shape_ok(&emoji.repeat(160)));
        // 161 chars (644 bytes): over both caps.
        assert!(!message_shape_ok(&emoji.repeat(161)));
        // 1..=160 chars of ASCII allowed.
        assert!(message_shape_ok(&"a".repeat(160)));
        assert!(!message_shape_ok(&"a".repeat(161)));
        // Whitespace-only trims to empty → rejected.
        assert!(!message_shape_ok("   "));
        assert!(!message_shape_ok(""));
    }

    #[test]
    fn unknown_method_is_unknown_method() {
        for method in ["pet.dance", "Status", "status ", "", "pets.list"] {
            let text = request_text(&format!(r#","method":"{method}""#));
            let err = parse_call(&envelope_ok(&text)).unwrap_err();
            assert_eq!(err.code, ErrorCode::UnknownMethod, "method: {method:?}");
            assert_eq!(err.id.as_deref(), Some("req-1"));
        }
    }

    #[test]
    fn events_subscribe_params_happy_paths() {
        let call = |params: &str| {
            let text = request_text(&format!(
                r#","method":"events.subscribe","params":{params}"#
            ));
            parse_call(&envelope_ok(&text))
        };
        assert_eq!(
            call(r#"{}"#).unwrap(),
            Call::EventsSubscribe(SubscribeParams { cursor: None })
        );
        // A JSON null cursor counts as absent.
        assert_eq!(
            call(r#"{"cursor":null}"#).unwrap(),
            Call::EventsSubscribe(SubscribeParams { cursor: None })
        );
        assert_eq!(
            call(r#"{"cursor":41}"#).unwrap(),
            Call::EventsSubscribe(SubscribeParams { cursor: Some(41) })
        );
        assert_eq!(
            call(r#"{"cursor":0}"#).unwrap(),
            Call::EventsSubscribe(SubscribeParams { cursor: Some(0) })
        );
        assert_eq!(
            call(&format!(r#"{{"cursor":{}}}"#, u64::MAX)).unwrap(),
            Call::EventsSubscribe(SubscribeParams {
                cursor: Some(u64::MAX)
            })
        );
        // Absent params: a subscriber without a cursor starts from now.
        let text = request_text(r#","method":"events.subscribe""#);
        assert_eq!(
            parse_call(&envelope_ok(&text)).unwrap(),
            Call::EventsSubscribe(SubscribeParams { cursor: None })
        );
    }

    #[test]
    fn events_subscribe_params_rejections() {
        let call = |params: &str| {
            let text = request_text(&format!(
                r#","method":"events.subscribe","params":{params}"#
            ));
            parse_call(&envelope_ok(&text))
        };
        for bad in [
            r#"{"cursor":41.5}"#,         // float
            r#"{"cursor":-1}"#,           // negative
            r#"{"cursor":"41"}"#,         // string
            r#"{"cursor":true}"#,         // boolean
            r#"{"cursor":[41]}"#,         // array
            r#"{"cursor":{"n":1}}"#,      // object
            r#"{"cursor":41,"extra":1}"#, // unknown key
            r#"{"cursr":41}"#,            // typo'd key
            r#"{"cursor":41,"kind":"x"}"#,
            r#""x""#,
            "[]",
            "5",
        ] {
            let err = call(bad)
                .err()
                .unwrap_or_else(|| panic!("params should be rejected: {bad}"));
            assert_eq!(err.code, ErrorCode::InvalidParams, "params: {bad}");
            assert_eq!(err.id.as_deref(), Some("req-1"));
        }
    }

    #[test]
    fn logs_append_params_happy_paths() {
        let call = |params: &str| {
            let text = request_text(&format!(r#","method":"logs.append","params":{params}"#));
            parse_call(&envelope_ok(&text))
        };
        let entry = |level: &str, message: &str, ts: &str| {
            format!(r#"{{"level":"{level}","message":{message}{ts}}}"#)
        };
        // One entry without ts.
        assert_eq!(
            call(&format!(
                r#"{{"service":"agterm","entries":[{}]}}"#,
                entry("info", r#""started""#, "")
            ))
            .unwrap(),
            Call::LogsAppend(LogsAppendParams {
                service: "agterm".to_owned(),
                entries: vec![LogEntryWire {
                    level: LogLevel::Info,
                    message: "started".to_owned(),
                    ts: None,
                }],
            })
        );
        // A multi-line stack trace is one message; a second entry carries
        // a ts; a null ts counts as absent.
        let ok = call(&format!(
            r#"{{"service":"ws.dev_1-x","entries":[{},{}]}}"#,
            entry("error", r#""boom\n\tat main.rs:42""#, ""),
            entry("warn", r#""careful""#, r#","ts":1765015872345"#)
        ))
        .unwrap();
        let Call::LogsAppend(params) = ok else {
            panic!("expected LogsAppend");
        };
        assert_eq!(params.service, "ws.dev_1-x");
        assert_eq!(params.entries[0].message, "boom\n\tat main.rs:42");
        assert_eq!(params.entries[0].ts, None);
        assert_eq!(params.entries[1].level, LogLevel::Warn);
        assert_eq!(params.entries[1].ts, Some(1_765_015_872_345));

        // Every level is accepted, the full id length too.
        for level in LogLevel::ALL {
            assert!(
                call(&format!(
                    r#"{{"service":"{}","entries":[{}]}}"#,
                    "a".repeat(MAX_LOG_SERVICE_CHARS),
                    entry(level.as_str(), r#""x""#, "")
                ))
                .is_ok(),
                "level {level} must be accepted"
            );
        }
        // Max message length is accepted.
        let long = format!(r#""{}""#, "m".repeat(MAX_LOG_MESSAGE_CHARS));
        assert!(
            call(&format!(
                r#"{{"service":"a","entries":[{}]}}"#,
                entry("info", &long, "")
            ))
            .is_ok()
        );
        // 64 entries fit.
        let many: Vec<String> = (0..MAX_LOG_ENTRIES)
            .map(|_| entry("info", r#""x""#, ""))
            .collect();
        assert!(
            call(&format!(
                r#"{{"service":"a","entries":[{}]}}"#,
                many.join(",")
            ))
            .is_ok()
        );
        // ts bounds: 0 and the cap are accepted.
        for ts in [0, MAX_LOG_TS_MS] {
            assert!(
                call(&format!(
                    r#"{{"service":"a","entries":[{}]}}"#,
                    entry("info", r#""x""#, &format!(r#","ts":{ts}"#))
                ))
                .is_ok()
            );
        }
    }

    #[test]
    fn logs_append_params_rejections() {
        let call = |params: &str| {
            let text = request_text(&format!(r#","method":"logs.append","params":{params}"#));
            parse_call(&envelope_ok(&text))
        };
        let one = |service: &str| {
            format!(r#"{{"service":{service},"entries":[{{"level":"info","message":"x"}}]}}"#)
        };
        let with_entry = |entry: &str| format!(r#"{{"service":"a","entries":[{entry}]}}"#);
        let with_entries = |entries: &str| format!(r#"{{"service":"a","entries":{entries}}}"#);

        let mut bad = vec![
            // container shape
            r#"{}"#.to_owned(),
            r#""x""#.to_owned(),
            "[]".to_owned(),
            // missing / extra top-level keys
            r#"{"service":"a"}"#.to_owned(),
            r#"{"entries":[]}"#.to_owned(),
            r#"{"service":"a","entries":[],"extra":1}"#.to_owned(),
            r#"{"service":"a","entires":[],"entries":[]}"#.to_owned(),
            // service id shape
            with_entries("[]"),
            with_entries(r#"{"level":"info","message":"x"}"#),
            with_entries(r#"[5]"#),
            with_entries(r#"[null]"#),
        ];
        for service in [
            r#""""#,
            r#""a/b""#,
            r#"".hidden""#,
            r#""-lead""#,
            r#""_lead""#,
            r#"".lead""#,
            r#""a b""#,
            r#""a\u0000b""#,
            r#""a\nb""#,
            r#""agterm/log""#,
            r#""dienst~1""#,
            r#""unïcode""#,
            "7",
            r#"null"#,
            r#"["a"]"#,
        ] {
            bad.push(one(service));
        }
        bad.push(one(&format!(
            r#""{}""#,
            "s".repeat(MAX_LOG_SERVICE_CHARS + 1)
        )));
        for entries in [
            "[]",
            r#"[{"level":"info"}]"#,
            r#"[{"message":"x"}]"#,
            r#"[{"level":"info","message":"x","extra":1}]"#,
            r#"[{"level":"info","message":"x","tss":1}]"#,
            r#"[{"level":"fatal","message":"x"}]"#,
            r#"[{"level":"Info","message":"x"}]"#,
            r#"[{"level":4,"message":"x"}]"#,
            r#"[{"level":"info","message":5}]"#,
            r#"[{"level":"info","message":""}]"#,
            r#"[{"level":"info","message":"a\u0001b"}]"#,
            r#"[{"level":"info","message":"a\rb"}]"#,
            r#"[{"level":"info","message":"a\u007fb"}]"#,
            r#"[{"level":"info","message":"x","ts":-1}]"#,
            r#"[{"level":"info","message":"x","ts":1.5}]"#,
            r#"[{"level":"info","message":"x","ts":"41"}]"#,
            r#"[{"level":"info","message":"x","ts":true}]"#,
            r#"[{"level":"info","message":"x","ts":253402300800000}]"#,
            r#"[{"level":"info","message":"x","ts":18446744073709551616}]"#,
            "[5]",
            "[null]",
            r#"[["level","info"]]"#,
        ] {
            bad.push(with_entries(entries));
        }
        bad.push(with_entry(&format!(
            r#"{{"level":"info","message":"{}"}}"#,
            "m".repeat(MAX_LOG_MESSAGE_CHARS + 1)
        )));
        let too_many: Vec<String> = (0..=MAX_LOG_ENTRIES)
            .map(|_| r#"{"level":"info","message":"x"}"#.to_owned())
            .collect();
        bad.push(with_entries(&format!("[{}]", too_many.join(","))));

        for params in bad {
            let err = call(&params)
                .err()
                .unwrap_or_else(|| panic!("params should be rejected: {params}"));
            assert_eq!(err.code, ErrorCode::InvalidParams, "params: {params}");
            assert_eq!(err.id.as_deref(), Some("req-1"));
        }
        // Absent params is invalid.
        let text = request_text(r#","method":"logs.append""#);
        assert_eq!(
            parse_call(&envelope_ok(&text)).unwrap_err().code,
            ErrorCode::InvalidParams
        );
    }

    #[test]
    fn service_and_log_message_shape_rules() {
        assert!(service_shape_ok("a"));
        assert!(service_shape_ok("agterm"));
        assert!(service_shape_ok("ws.dev_1-x"));
        assert!(service_shape_ok(&format!(
            "9{}",
            "-".repeat(MAX_LOG_SERVICE_CHARS - 1)
        )));
        assert!(!service_shape_ok(""));
        assert!(!service_shape_ok(".a"));
        assert!(!service_shape_ok("-a"));
        assert!(!service_shape_ok("a/b"));
        assert!(!service_shape_ok("a\\b"));
        assert!(!service_shape_ok(&"a".repeat(MAX_LOG_SERVICE_CHARS + 1)));
        assert!(!service_shape_ok("a b"));
        assert!(!service_shape_ok("é"));

        assert!(log_message_shape_ok("x"));
        assert!(log_message_shape_ok(
            "boom\n    at main.rs:42\n    at lib.rs:7"
        ));
        assert!(log_message_shape_ok("col\tvalue"));
        assert!(log_message_shape_ok(&"m".repeat(MAX_LOG_MESSAGE_CHARS)));
        assert!(log_message_shape_ok("unicode → ✓ 漢字 🎉"));
        assert!(!log_message_shape_ok(""));
        assert!(!log_message_shape_ok(
            &"m".repeat(MAX_LOG_MESSAGE_CHARS + 1)
        ));
        for bad in [
            "a\u{0}b", "a\u{1f}b", "a\u{7f}b", "cr\r", "a\u{b}b", "a\u{c}b",
        ] {
            assert!(!log_message_shape_ok(bad), "message: {bad:?}");
        }
    }

    #[test]
    fn sessions_params_happy_path() {
        let call = |params: &str| {
            let text = request_text(&format!(r#","method":"sessions.report","params":{params}"#));
            parse_call(&envelope_ok(&text))
        };
        assert_eq!(
            call(
                r#"{"provider":"agterm","sessions":[{"id":"s1","status":"running"},{"id":"s2","status":"blocked"},{"id":"s3","status":"completed"},{"id":"s4","status":"idle"}]}"#
            )
            .unwrap(),
            Call::Sessions(SessionsParams {
                provider: "agterm".to_owned(),
                sessions: vec![
                    SessionReportWire {
                        id: "s1".to_owned(),
                        status: SessionStatus::Running
                    },
                    SessionReportWire {
                        id: "s2".to_owned(),
                        status: SessionStatus::Blocked
                    },
                    SessionReportWire {
                        id: "s3".to_owned(),
                        status: SessionStatus::Completed
                    },
                    SessionReportWire {
                        id: "s4".to_owned(),
                        status: SessionStatus::Idle
                    },
                ]
            })
        );
        // An empty array is the provider clear; an absent params object is
        // not (provider + sessions are both required).
        assert_eq!(
            call(r#"{"provider":"agterm","sessions":[]}"#).unwrap(),
            Call::Sessions(SessionsParams {
                provider: "agterm".to_owned(),
                sessions: vec![]
            })
        );
        let text = request_text(r#","method":"sessions.report""#);
        assert_eq!(
            parse_call(&envelope_ok(&text)).unwrap_err().code,
            ErrorCode::InvalidParams
        );
    }

    #[test]
    fn sessions_params_rejections() {
        let call = |params: &str| {
            let text = request_text(&format!(r#","method":"sessions.report","params":{params}"#));
            parse_call(&envelope_ok(&text))
        };
        for bad in [
            // provider shape: length + control characters.
            r#"{"provider":"","sessions":[]}"#,
            &format!(
                r#"{{"provider":"{}","sessions":[]}}"#,
                "p".repeat(MAX_PROVIDER_CHARS + 1)
            ),
            r#"{"provider":"a\u0001b","sessions":[]}"#,
            r#"{"provider":"a\u007fb","sessions":[]}"#,
            // sessions container + entry shapes.
            r#"{"provider":"agterm"}"#,
            r#"{"provider":"agterm","sessions":{}}"#,
            r#"{"provider":"agterm","sessions":"x"}"#,
            r#"{"provider":"agterm","sessions":[5]}"#,
            r#"{"provider":"agterm","sessions":[null]}"#,
            // no name field at all — exactly id + status.
            r#"{"provider":"agterm","sessions":[{"id":"s1","status":"running","name":"secret"}]}"#,
            r#"{"provider":"agterm","sessions":[{"id":"s1"}]}"#,
            r#"{"provider":"agterm","sessions":[{"status":"running"}]}"#,
            // id shape + duplicates within the report.
            r#"{"provider":"agterm","sessions":[{"id":"","status":"running"}]}"#,
            r#"{"provider":"agterm","sessions":[{"id":"a\u0000b","status":"running"}]}"#,
            &format!(
                r#"{{"provider":"agterm","sessions":[{{"id":"{}","status":"running"}}]}}"#,
                "i".repeat(MAX_SESSION_ID_CHARS + 1)
            ),
            r#"{"provider":"agterm","sessions":[{"id":"s1","status":"running"},{"id":"s1","status":"idle"}]}"#,
            // status vocabulary.
            r#"{"provider":"agterm","sessions":[{"id":"s1","status":"active"}]}"#,
            r#"{"provider":"agterm","sessions":[{"id":"s1","status":"Running"}]}"#,
            // unknown params keys.
            r#"{"provider":"agterm","sessions":[],"extra":1}"#,
            "{}",
            r#""x""#,
        ] {
            let err = call(bad).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidParams, "params: {bad}");
        }
        // 64 sessions fit; 65 do not (ids must stay unique within a report).
        let sessions = |n: usize| {
            let entries: Vec<String> = (0..n)
                .map(|i| format!(r#"{{"id":"s{i}","status":"running"}}"#))
                .collect();
            format!(
                r#"{{"provider":"agterm","sessions":[{}]}}"#,
                entries.join(",")
            )
        };
        assert!(call(&sessions(MAX_SESSIONS_PER_REPORT)).is_ok());
        assert!(call(&sessions(MAX_SESSIONS_PER_REPORT + 1)).is_err());
    }

    #[test]
    fn provider_and_session_id_shape_rules() {
        assert!(provider_shape_ok("agterm"));
        assert!(provider_shape_ok(&"p".repeat(MAX_PROVIDER_CHARS)));
        assert!(!provider_shape_ok(""));
        assert!(!provider_shape_ok(&"p".repeat(MAX_PROVIDER_CHARS + 1)));
        assert!(!provider_shape_ok("a\tb"));
        assert!(!provider_shape_ok("a\nb"));
        assert!(provider_shape_ok("user@host (ok)")); // other chars fine

        assert!(session_id_shape_ok("s"));
        assert!(session_id_shape_ok(&"i".repeat(MAX_SESSION_ID_CHARS)));
        assert!(!session_id_shape_ok(""));
        assert!(!session_id_shape_ok(&"i".repeat(MAX_SESSION_ID_CHARS + 1)));
        assert!(!session_id_shape_ok("a\u{1}b"));
        assert!(!session_id_shape_ok("a\u{7f}b"));
        assert!(session_id_shape_ok("user@host:path-1")); // other chars fine
    }
}
