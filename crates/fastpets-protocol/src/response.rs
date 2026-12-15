//! Response envelope `{"id":…,"ok":…,"result"|"error":…}` and the
//! ≤4096-byte line guarantee.

use serde::Serialize;
use serde_json::Value;

use crate::MAX_LINE_BYTES;
use crate::error::ErrorCode;

/// The `error` body: code + fixed generic message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: &'static str,
}

/// A response envelope. Exactly one of `result` / `error` is set;
/// the other is omitted from the wire form.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Response {
    /// Echoed request id, `null` when the line did not parse as JSON (or
    /// the id was not a string).
    pub id: Option<String>,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorBody>,
}

impl Response {
    /// A success response carrying `result`. If the result fails to
    /// serialize (a backend returned a non-representable value), falls
    /// back to an `internal` error response.
    pub fn ok(id: Option<String>, result: impl Serialize) -> Self {
        match serde_json::to_value(&result) {
            Ok(value) => Self {
                id,
                ok: true,
                result: Some(value),
                error: None,
            },
            Err(_) => Self::error(id, ErrorCode::Internal),
        }
    }

    /// An error response with the code's fixed generic message.
    pub fn error(id: Option<String>, code: ErrorCode) -> Self {
        Self {
            id,
            ok: false,
            result: None,
            error: Some(ErrorBody {
                code,
                message: code.generic_message(),
            }),
        }
    }

    /// Serialize to the single wire line (newline-terminated), enforcing
    /// the ≤ [`MAX_LINE_BYTES`] + 1 newline budget. A pathological echo id
    /// (e.g. a multi-kilobyte malformed id) can push an error response over
    /// the cap; in that case the echo is dropped (verbatim-or-nothing) and
    /// the response re-serialized with `id: null`.
    pub fn to_line(&self) -> String {
        let mut text = serde_json::to_string(self).expect("responses always serialize");
        if text.len() > MAX_LINE_BYTES && self.id.is_some() {
            let stripped = Self {
                id: None,
                ..self.clone()
            };
            text = serde_json::to_string(&stripped).expect("responses always serialize");
            debug_assert!(
                text.len() <= MAX_LINE_BYTES,
                "response without echo still exceeds the line cap"
            );
        }
        text.push('\n');
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ok_response_shape() {
        let response = Response::ok(
            Some("req-1".to_owned()),
            serde_json::json!({"shown": true, "reaction": "working"}),
        );
        let value: Value = serde_json::from_str(response.to_line().trim_end()).unwrap();
        assert_eq!(value["id"], "req-1");
        assert_eq!(value["ok"], true);
        assert_eq!(value["result"]["reaction"], "working");
        assert!(value.get("error").is_none());
    }

    #[test]
    fn error_response_shape_and_null_id() {
        let response = Response::error(None, ErrorCode::Unauthorized);
        let line = response.to_line();
        assert_eq!(
            line,
            r#"{"id":null,"ok":false,"error":{"code":"unauthorized","message":"Request rejected."}}"#
                .to_owned()
                + "\n"
        );
    }

    #[test]
    fn to_line_is_newline_terminated_and_capped() {
        let response = Response::ok(
            Some("req-1".to_owned()),
            serde_json::json!({"state": {"reaction": "idle"}}),
        );
        let line = response.to_line();
        assert!(line.ends_with('\n'));
        assert!(line.len() <= MAX_LINE_BYTES + 1);
        assert_eq!(line.matches('\n').count(), 1);
    }

    #[test]
    fn oversized_echo_id_is_dropped_to_keep_the_line_capped() {
        let giant = "x".repeat(8_000); // valid JSON string, malformed id
        let response = Response::error(Some(giant), ErrorCode::InvalidRequest);
        let line = response.to_line();
        assert!(
            line.len() <= MAX_LINE_BYTES + 1,
            "line must stay within the cap, got {}",
            line.len()
        );
        let value: Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(value["id"], Value::Null);
        assert_eq!(value["error"]["code"], "invalid_request");
    }

    #[test]
    fn internal_error_code_is_representable() {
        let response = Response::error(Some("req-1".to_owned()), ErrorCode::Internal);
        let value: Value = serde_json::from_str(response.to_line().trim_end()).unwrap();
        assert_eq!(value["error"]["code"], "internal");
    }
}
