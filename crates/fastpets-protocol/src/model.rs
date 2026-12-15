//! Protocol result shapes (`status` / `pet.react` / `pet.say` /
//! `sessions.report` / `events.subscribe`), produced by the server's
//! [`PetBackend`](fastpets_server::PetBackend) implementations and
//! serialized verbatim into responses.
//!
//! Wire naming follows openpets: `displayName` camelCase, `label` omitted
//! when unset, `reaction` omitted from say-results when the request did not
//! supply one, `sessions` omitted from status-results until the first
//! `sessions.report` arrived (plan 10), `sessions` omitted from event
//! lines in legacy mode (plan 11).

use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::reaction::Reaction;

/// A session's work status, as carried by `sessions.report`. agterm's
/// `active` translates to `running` client-side; the other three keep
/// their names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionStatus {
    Running,
    Blocked,
    Completed,
    Idle,
}

impl SessionStatus {
    /// Every status, in wire order.
    pub const ALL: [SessionStatus; 4] = [
        SessionStatus::Running,
        SessionStatus::Blocked,
        SessionStatus::Completed,
        SessionStatus::Idle,
    ];

    /// The wire string for this status.
    pub const fn as_str(self) -> &'static str {
        match self {
            SessionStatus::Running => "running",
            SessionStatus::Blocked => "blocked",
            SessionStatus::Completed => "completed",
            SessionStatus::Idle => "idle",
        }
    }
}

impl std::fmt::Display for SessionStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A string that is not one of the four session statuses.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown session status {0:?}")]
pub struct ParseSessionStatusError(String);

impl FromStr for SessionStatus {
    type Err = ParseSessionStatusError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        SessionStatus::ALL
            .iter()
            .find(|status| status.as_str() == s)
            .copied()
            .ok_or_else(|| ParseSessionStatusError(s.to_owned()))
    }
}

/// One session as carried in a `sessions.report`: id + status, nothing
/// else — names stay client-side so nothing sensitive can reach the wire
/// or the logs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionReportWire {
    pub id: String,
    pub status: SessionStatus,
}

/// `sessions.report` params: one provider's FULL session set. The report
/// replaces exactly this provider's stored set; other providers keep
/// theirs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionsParams {
    pub provider: String,
    pub sessions: Vec<SessionReportWire>,
}

/// Session counts over ALL providers, as reported in `sessions.report`
/// results and (after the first report) in `status`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCounts {
    pub providers: u32,
    pub running: u32,
    pub blocked: u32,
    pub completed: u32,
    pub idle: u32,
}

/// `sessions.report` result body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionsOutcome {
    /// False when no window is up (state is still applied).
    pub shown: bool,
    /// The mood derived from ALL providers' sessions after the apply.
    pub reaction: Reaction,
    /// The counts over ALL providers after the apply.
    pub counts: SessionCounts,
}

/// The active pet, as reported by `status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PetInfo {
    /// Pet id (`"builtin"` for the bundled Hoodie Cat).
    pub id: String,
    /// Human-readable name (openpets wire key: `displayName`).
    #[serde(rename = "displayName")]
    pub display_name: String,
    /// True when this is a bundled pet, not a user-installed one.
    pub builtin: bool,
}

/// The pet's current state, as reported by `status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateInfo {
    /// Current reaction.
    pub reaction: Reaction,
    /// Optional activity label (e.g. the running command); omitted when
    /// unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// `status` result body. The server adds `appRunning: true` and
/// `protocolVersion: 1` on top of this when serializing the response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusInfo {
    pub pet: PetInfo,
    pub state: StateInfo,
    /// False while running `--headless` without a window.
    pub visible: bool,
    /// Session aggregation over ALL providers. Absent until the first
    /// `sessions.report` arrived (additive, plan 10: old clients ignore
    /// it; absence IS legacy mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<SessionCounts>,
}

/// `pet.react` result body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactOutcome {
    /// False when no window is up (state is still applied).
    pub shown: bool,
    /// The reaction that was applied.
    pub reaction: Reaction,
}

/// `pet.say` result body. `reaction` is included ONLY when the request
/// supplied one (enforced by the server, not the backend).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SayOutcome {
    pub shown: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reaction: Option<Reaction>,
}

/// The closed set of event kinds a `events.subscribe` stream can carry
/// (plan 11). Exactly one value exists today; a client that does not
/// know a kind skips that event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EventKind {
    #[serde(rename = "pet.double_click")]
    PetDoubleClick,
}

impl EventKind {
    /// Every kind, in wire order.
    pub const ALL: [EventKind; 1] = [EventKind::PetDoubleClick];

    /// The wire string for this kind.
    pub const fn as_str(self) -> &'static str {
        match self {
            EventKind::PetDoubleClick => "pet.double_click",
        }
    }
}

impl std::fmt::Display for EventKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A string that is not one of the event kinds.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown event kind {0:?}")]
pub struct ParseEventKindError(String);

impl FromStr for EventKind {
    type Err = ParseEventKindError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        EventKind::ALL
            .iter()
            .find(|kind| kind.as_str() == s)
            .copied()
            .ok_or_else(|| ParseEventKindError(s.to_owned()))
    }
}

/// One event as stored in the server's event log and written as ONE bare
/// NDJSON line per event on an `events.subscribe` stream (no envelope —
/// the first stream line is the ack envelope, every later line is this
/// object; plan 11). `seq` grows by one per event within one fastpets
/// run; `sessions` is the counts object over all providers, present only
/// in sessions mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PetEventWire {
    pub seq: u64,
    pub kind: EventKind,
    /// The mood at click time.
    pub reaction: Reaction,
    /// The session counts at click time; `None` in legacy mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<SessionCounts>,
}

/// `events.subscribe` ack result body, written at once (before any event
/// line): the server's current cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventsAck {
    pub cursor: u64,
}

/// A log level, as carried by `logs.append` (plan 12). Lowercase on the
/// wire, like `tracing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    /// Every level, in wire order (least to most severe).
    pub const ALL: [LogLevel; 5] = [
        LogLevel::Trace,
        LogLevel::Debug,
        LogLevel::Info,
        LogLevel::Warn,
        LogLevel::Error,
    ];

    /// The wire string for this level.
    pub const fn as_str(self) -> &'static str {
        match self {
            LogLevel::Trace => "trace",
            LogLevel::Debug => "debug",
            LogLevel::Info => "info",
            LogLevel::Warn => "warn",
            LogLevel::Error => "error",
        }
    }

    /// The 5-character token stored at the head of a log file line
    /// (padded so the message column lines up).
    pub const fn file_token(self) -> &'static str {
        match self {
            LogLevel::Trace => "TRACE",
            LogLevel::Debug => "DEBUG",
            LogLevel::Info => "INFO ",
            LogLevel::Warn => "WARN ",
            LogLevel::Error => "ERROR",
        }
    }

    /// The dot this level puts on a service that has it unseen: only
    /// `warn` and `error` draw the pet's attention.
    pub const fn unread_kind(self) -> UnreadKind {
        match self {
            LogLevel::Trace | LogLevel::Debug | LogLevel::Info => UnreadKind::Plain,
            LogLevel::Warn => UnreadKind::Warn,
            LogLevel::Error => UnreadKind::Error,
        }
    }
}

impl std::fmt::Display for LogLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A string that is not one of the five log levels.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown log level {0:?}")]
pub struct ParseLogLevelError(String);

impl FromStr for LogLevel {
    type Err = ParseLogLevelError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        LogLevel::ALL
            .iter()
            .find(|level| level.as_str() == s)
            .copied()
            .ok_or_else(|| ParseLogLevelError(s.to_owned()))
    }
}

/// The worst unseen level of a service (plan 12). Drives every unread
/// dot: the sidebar's and the pet pill's. `Plain` means "there are unseen
/// logs, none of them a warning".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnreadKind {
    /// Unseen `trace` / `debug` / `info` logs only — a white dot.
    Plain,
    /// At least one unseen `warn` log — a yellow dot.
    Warn,
    /// At least one unseen `error` log — a red dot.
    Error,
}

impl UnreadKind {
    /// Severity order: `Plain < Warn < Error`.
    pub const fn rank(self) -> u8 {
        match self {
            UnreadKind::Plain => 0,
            UnreadKind::Warn => 1,
            UnreadKind::Error => 2,
        }
    }

    /// The more severe of two kinds.
    pub const fn worse(self, other: Self) -> Self {
        if self.rank() >= other.rank() {
            self
        } else {
            other
        }
    }

    /// `None` for `Plain` — a plain unseen log never changes the pet;
    /// `Some(kind)` for the kinds that do.
    pub const fn attention(self) -> Option<Self> {
        match self {
            UnreadKind::Plain => None,
            kind => Some(kind),
        }
    }
}

/// One log entry as carried by `logs.append` (plan 12). `message` may
/// contain `\n` and `\t` (a stack trace is one message); every other
/// control character is rejected. `ts` is milliseconds since the Unix
/// epoch; absent means "the server stamps the receipt time".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntryWire {
    pub level: LogLevel,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<u64>,
}

/// `logs.append` params: exactly `{service, entries}`. The service id is
/// also the file name stem, so its shape is strict (see
/// [`crate::service_shape_ok`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogsAppendParams {
    pub service: String,
    pub entries: Vec<LogEntryWire>,
}

/// `logs.append` result body: how many entries the store wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogAppendOutcome {
    pub stored: u16,
}

/// `events.subscribe` params: one optional key, `cursor` — the seq of the
/// last event the client received. `None` (absent, `{}`, or `null`) means
/// "from now". A cursor ahead of the server (a fastpets restart) replays
/// nothing and continues live.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscribeParams {
    pub cursor: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_info_serializes_with_openpets_key_names() {
        let info = StatusInfo {
            pet: PetInfo {
                id: "builtin".to_string(),
                display_name: "Hoodie Cat".to_string(),
                builtin: true,
            },
            state: StateInfo {
                reaction: Reaction::Working,
                label: None,
            },
            visible: false,
            sessions: None,
        };
        let value: serde_json::Value = serde_json::to_value(&info).unwrap();
        assert_eq!(value["pet"]["displayName"], "Hoodie Cat");
        assert_eq!(value["pet"]["builtin"], true);
        assert_eq!(value["state"]["reaction"], "working");
        // `label` omitted entirely when None.
        assert!(value["state"].get("label").is_none());
        assert_eq!(value["visible"], false);
        // `sessions` omitted entirely in legacy mode.
        assert!(value.get("sessions").is_none());
    }

    #[test]
    fn status_info_includes_sessions_counts_only_after_reports() {
        let base = StatusInfo {
            pet: PetInfo {
                id: "builtin".to_string(),
                display_name: "Hoodie Cat".to_string(),
                builtin: true,
            },
            state: StateInfo {
                reaction: Reaction::Waiting,
                label: None,
            },
            visible: true,
            sessions: None,
        };
        let with = StatusInfo {
            sessions: Some(SessionCounts {
                providers: 2,
                running: 1,
                blocked: 1,
                completed: 0,
                idle: 3,
            }),
            ..base.clone()
        };
        let value: serde_json::Value = serde_json::to_value(&with).unwrap();
        assert_eq!(
            value["sessions"],
            serde_json::json!({
                "providers": 2,
                "running": 1,
                "blocked": 1,
                "completed": 0,
                "idle": 3
            })
        );
        // Round-trips back (old clients ignore the extra key).
        let back: StatusInfo = serde_json::from_value(value).unwrap();
        assert_eq!(back, with);
        // A legacy-shaped body (no `sessions` key) still deserializes.
        let legacy: StatusInfo =
            serde_json::from_value(serde_json::to_value(&base).unwrap()).unwrap();
        assert_eq!(legacy.sessions, None);
    }

    #[test]
    fn state_info_includes_label_when_set() {
        let state = StateInfo {
            reaction: Reaction::Running,
            label: Some("cargo test".to_string()),
        };
        let value: serde_json::Value = serde_json::to_value(&state).unwrap();
        assert_eq!(value["label"], "cargo test");
    }

    #[test]
    fn react_outcome_always_carries_reaction() {
        let outcome = ReactOutcome {
            shown: true,
            reaction: Reaction::Testing,
        };
        let text = serde_json::to_string(&outcome).unwrap();
        assert_eq!(text, r#"{"shown":true,"reaction":"testing"}"#);
    }

    #[test]
    fn say_outcome_omits_reaction_when_none() {
        let without = SayOutcome {
            shown: true,
            reaction: None,
        };
        assert_eq!(
            serde_json::to_string(&without).unwrap(),
            r#"{"shown":true}"#
        );
        let with = SayOutcome {
            shown: false,
            reaction: Some(Reaction::Waving),
        };
        assert_eq!(
            serde_json::to_string(&with).unwrap(),
            r#"{"shown":false,"reaction":"waving"}"#
        );
    }

    #[test]
    fn session_status_wire_strings_roundtrip() {
        for status in SessionStatus::ALL {
            assert_eq!(status.as_str().parse::<SessionStatus>(), Ok(status));
            assert_eq!(
                serde_json::to_string(&status).unwrap(),
                format!(r#""{}""#, status.as_str())
            );
            assert_eq!(
                serde_json::from_str::<SessionStatus>(&format!(r#""{}""#, status.as_str()))
                    .unwrap(),
                status
            );
        }
        assert_eq!(SessionStatus::Running.as_str(), "running");
        assert_eq!(SessionStatus::Blocked.as_str(), "blocked");
        assert_eq!(SessionStatus::Completed.as_str(), "completed");
        assert_eq!(SessionStatus::Idle.as_str(), "idle");
        for bad in ["Running", "active", "run", "", "done"] {
            assert!(bad.parse::<SessionStatus>().is_err(), "status: {bad:?}");
        }
    }

    #[test]
    fn sessions_outcome_serializes_the_plan_shape() {
        let outcome = SessionsOutcome {
            shown: true,
            reaction: Reaction::Waiting,
            counts: SessionCounts {
                providers: 1,
                running: 1,
                blocked: 1,
                completed: 0,
                idle: 0,
            },
        };
        assert_eq!(
            serde_json::to_string(&outcome).unwrap(),
            r#"{"shown":true,"reaction":"waiting","counts":{"providers":1,"running":1,"blocked":1,"completed":0,"idle":0}}"#
        );
    }

    #[test]
    fn sessions_params_deserialize_the_plan_shape() {
        let params: SessionsParams = serde_json::from_str(
            r#"{"provider":"agterm","sessions":[{"id":"s1","status":"running"},{"id":"s2","status":"blocked"}]}"#,
        )
        .unwrap();
        assert_eq!(params.provider, "agterm");
        assert_eq!(
            params.sessions,
            vec![
                SessionReportWire {
                    id: "s1".to_owned(),
                    status: SessionStatus::Running
                },
                SessionReportWire {
                    id: "s2".to_owned(),
                    status: SessionStatus::Blocked
                },
            ]
        );
        // An empty report is a valid clear of the provider's set.
        let clear: SessionsParams =
            serde_json::from_str(r#"{"provider":"agterm","sessions":[]}"#).unwrap();
        assert!(clear.sessions.is_empty());
    }

    #[test]
    fn event_kind_wire_strings_roundtrip() {
        for kind in EventKind::ALL {
            assert_eq!(kind.as_str().parse::<EventKind>(), Ok(kind));
            assert_eq!(
                serde_json::to_string(&kind).unwrap(),
                format!(r#""{}""#, kind.as_str())
            );
            assert_eq!(
                serde_json::from_str::<EventKind>(&format!(r#""{}""#, kind.as_str())).unwrap(),
                kind
            );
        }
        assert_eq!(EventKind::PetDoubleClick.as_str(), "pet.double_click");
        for bad in [
            "PetDoubleClick",
            "pet.doubleclick",
            "pet.click",
            "",
            "double_click",
        ] {
            assert!(bad.parse::<EventKind>().is_err(), "kind: {bad:?}");
        }
    }

    #[test]
    fn pet_event_serializes_the_plan_line_shape() {
        // Sessions mode: the counts ride along (~150 bytes, far under cap).
        let event = PetEventWire {
            seq: 42,
            kind: EventKind::PetDoubleClick,
            reaction: Reaction::Waiting,
            sessions: Some(SessionCounts {
                providers: 1,
                running: 1,
                blocked: 1,
                completed: 0,
                idle: 0,
            }),
        };
        let text = serde_json::to_string(&event).unwrap();
        assert_eq!(
            text,
            r#"{"seq":42,"kind":"pet.double_click","reaction":"waiting","sessions":{"providers":1,"running":1,"blocked":1,"completed":0,"idle":0}}"#
        );
        assert!(text.len() <= 256, "one line stays near 150 bytes: {text}");
        // Round-trips.
        assert_eq!(serde_json::from_str::<PetEventWire>(&text).unwrap(), event);
        // Legacy mode: `sessions` omitted entirely.
        let legacy = PetEventWire {
            seq: 7,
            kind: EventKind::PetDoubleClick,
            reaction: Reaction::Idle,
            sessions: None,
        };
        let text = serde_json::to_string(&legacy).unwrap();
        assert_eq!(
            text,
            r#"{"seq":7,"kind":"pet.double_click","reaction":"idle"}"#
        );
        // A legacy-shaped line (no `sessions` key) still deserializes.
        assert_eq!(serde_json::from_str::<PetEventWire>(&text).unwrap(), legacy);
    }

    #[test]
    fn log_level_wire_strings_roundtrip() {
        for level in LogLevel::ALL {
            assert_eq!(level.as_str().parse::<LogLevel>(), Ok(level));
            assert_eq!(
                serde_json::to_string(&level).unwrap(),
                format!("\"{}\"", level.as_str())
            );
            assert_eq!(
                serde_json::from_str::<LogLevel>(&format!("\"{}\"", level.as_str())).unwrap(),
                level
            );
        }
        assert_eq!(LogLevel::Trace.as_str(), "trace");
        assert_eq!(LogLevel::Error.as_str(), "error");
        for bad in ["ERROR", "Warning", "fatal", "verbose", "", "info "] {
            assert!(bad.parse::<LogLevel>().is_err(), "level: {bad:?}");
        }
    }

    #[test]
    fn log_level_file_tokens_are_five_characters() {
        for level in LogLevel::ALL {
            assert_eq!(level.file_token().len(), 5, "{level:?}");
        }
        assert_eq!(LogLevel::Info.file_token(), "INFO ");
        assert_eq!(LogLevel::Error.file_token(), "ERROR");
    }

    #[test]
    fn unread_kind_orders_and_attention() {
        assert!(UnreadKind::Error.rank() > UnreadKind::Warn.rank());
        assert!(UnreadKind::Warn.rank() > UnreadKind::Plain.rank());
        // The worse of two kinds, both orders.
        assert_eq!(UnreadKind::Warn.worse(UnreadKind::Error), UnreadKind::Error);
        assert_eq!(
            UnreadKind::Error.worse(UnreadKind::Plain),
            UnreadKind::Error
        );
        assert_eq!(
            UnreadKind::Plain.worse(UnreadKind::Plain),
            UnreadKind::Plain
        );
        // Only warn and error reach the pet.
        assert_eq!(UnreadKind::Plain.attention(), None);
        assert_eq!(UnreadKind::Warn.attention(), Some(UnreadKind::Warn));
        assert_eq!(UnreadKind::Error.attention(), Some(UnreadKind::Error));
    }

    #[test]
    fn log_level_maps_to_its_unread_kind() {
        assert_eq!(LogLevel::Trace.unread_kind(), UnreadKind::Plain);
        assert_eq!(LogLevel::Debug.unread_kind(), UnreadKind::Plain);
        assert_eq!(LogLevel::Info.unread_kind(), UnreadKind::Plain);
        assert_eq!(LogLevel::Warn.unread_kind(), UnreadKind::Warn);
        assert_eq!(LogLevel::Error.unread_kind(), UnreadKind::Error);
    }

    #[test]
    fn logs_append_shapes_serialize_the_plan_shape() {
        let params: LogsAppendParams = serde_json::from_str(
            r#"{"service":"agterm","entries":[{"level":"error","message":"boom\n    at main.rs:42"},{"level":"info","message":"started","ts":1765015872345}]}"#,
        )
        .unwrap();
        assert_eq!(params.service, "agterm");
        assert_eq!(params.entries.len(), 2);
        assert_eq!(params.entries[0].level, LogLevel::Error);
        assert_eq!(params.entries[0].ts, None);
        assert_eq!(params.entries[1].ts, Some(1_765_015_872_345));
        // `ts` is omitted when absent; everything else round-trips.
        let value: serde_json::Value = serde_json::to_value(&params).unwrap();
        assert!(value["entries"][0].get("ts").is_none());
        assert_eq!(
            serde_json::from_value::<LogsAppendParams>(value).unwrap(),
            params
        );

        assert_eq!(
            serde_json::to_string(&LogAppendOutcome { stored: 2 }).unwrap(),
            r#"{"stored":2}"#
        );
    }

    #[test]
    fn events_ack_serializes_the_cursor_only() {
        let ack = EventsAck { cursor: 41 };
        assert_eq!(serde_json::to_string(&ack).unwrap(), r#"{"cursor":41}"#);
        assert_eq!(
            serde_json::from_str::<EventsAck>(r#"{"cursor":0}"#).unwrap(),
            EventsAck { cursor: 0 }
        );
    }
}
