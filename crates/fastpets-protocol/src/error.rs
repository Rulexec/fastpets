//! The seven `fastpets-remote` v1 error codes and their fixed generic
//! messages. Messages are deliberately short and non-revealing (redaction
//! discipline: never echo params, tokens, or message text back).

use serde::{Deserialize, Serialize};

/// Every error code on the wire, with its fixed generic message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Line was not parseable JSON, or the envelope was structurally wrong
    /// (missing/mistyped fields, wrong `protocol` string, malformed `id`).
    InvalidRequest,
    /// `version` was present but not the integer `1`.
    InvalidVersion,
    /// `method` is not one of `status | pet.react | pet.say |
    /// sessions.report | events.subscribe | logs.append`.
    UnknownMethod,
    /// Params missing, mistyped, unknown keys, bad reaction, bad message.
    InvalidParams,
    /// Token missing shape or did not match. Message: "Request rejected."
    Unauthorized,
    /// Peer exceeded its per-IP budget.
    RateLimited,
    /// Server-side failure while dispatching. Never retried blind.
    Internal,
}

impl ErrorCode {
    /// The wire string (kebab-case, as in the plan).
    pub const fn as_str(self) -> &'static str {
        match self {
            ErrorCode::InvalidRequest => "invalid_request",
            ErrorCode::InvalidVersion => "invalid_version",
            ErrorCode::UnknownMethod => "unknown_method",
            ErrorCode::InvalidParams => "invalid_params",
            ErrorCode::Unauthorized => "unauthorized",
            ErrorCode::RateLimited => "rate_limited",
            ErrorCode::Internal => "internal",
        }
    }

    /// The fixed, generic human message for this code.
    pub const fn generic_message(self) -> &'static str {
        match self {
            ErrorCode::InvalidRequest => "Malformed request.",
            ErrorCode::InvalidVersion => "Unsupported protocol version.",
            ErrorCode::UnknownMethod => "Unknown method.",
            ErrorCode::InvalidParams => "Invalid params.",
            ErrorCode::Unauthorized => "Request rejected.",
            ErrorCode::RateLimited => "Too many requests.",
            ErrorCode::Internal => "Internal error.",
        }
    }
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_code_serializes_to_its_wire_string() {
        let cases = [
            (ErrorCode::InvalidRequest, "\"invalid_request\""),
            (ErrorCode::InvalidVersion, "\"invalid_version\""),
            (ErrorCode::UnknownMethod, "\"unknown_method\""),
            (ErrorCode::InvalidParams, "\"invalid_params\""),
            (ErrorCode::Unauthorized, "\"unauthorized\""),
            (ErrorCode::RateLimited, "\"rate_limited\""),
            (ErrorCode::Internal, "\"internal\""),
        ];
        for (code, wire) in cases {
            assert_eq!(serde_json::to_string(&code).unwrap(), wire);
            assert_eq!(serde_json::from_str::<ErrorCode>(wire).unwrap(), code);
        }
    }

    #[test]
    fn generic_messages_are_short_and_fixed() {
        for code in [
            ErrorCode::InvalidRequest,
            ErrorCode::InvalidVersion,
            ErrorCode::UnknownMethod,
            ErrorCode::InvalidParams,
            ErrorCode::Unauthorized,
            ErrorCode::RateLimited,
            ErrorCode::Internal,
        ] {
            let msg = code.generic_message();
            assert!(!msg.is_empty());
            assert!(msg.len() <= 32, "{code}: {msg}");
            assert!(msg.ends_with('.') || msg.ends_with('!'), "{code}: {msg}");
        }
        assert_eq!(
            ErrorCode::Unauthorized.generic_message(),
            "Request rejected."
        );
    }
}
