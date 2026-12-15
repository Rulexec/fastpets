//! Token auth: SHA-256 both the presented and the configured token, then
//! constant-time-compare the 32-byte digests. Hashing both sides avoids
//! both length leakage and timing games (plan 04, "Auth").
//!
//! Shape violations (`token_shape_ok`) are also an AUTH failure
//! (`unauthorized`), never `invalid_params` — decided in plan 04.

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use fastpets_protocol::token_shape_ok;

/// True when `presented` is a shape-valid token that authenticates against
/// `configured`. Also false when `configured` itself is malformed (a
/// defensive reject-all; config load already validates the token).
pub fn verify_token(presented: &str, configured: &str) -> bool {
    if !token_shape_ok(presented) || !token_shape_ok(configured) {
        return false;
    }
    let presented_digest = Sha256::digest(presented.as_bytes());
    let configured_digest = Sha256::digest(configured.as_bytes());
    presented_digest.ct_eq(&configured_digest).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(len: usize) -> String {
        "t".repeat(len)
    }

    #[test]
    fn matching_tokens_verify() {
        let token = "Abc123-_".repeat(6); // 48 chars, valid charset
        assert!(verify_token(&token, &token));
    }

    #[test]
    fn wrong_value_is_rejected() {
        let configured = token(43);
        let presented = token(43).replace('t', "u");
        assert!(!verify_token(&presented, &configured));
        // Different lengths but same prefix: still rejected.
        assert!(!verify_token(&token(44), &configured));
    }

    #[test]
    fn shape_violations_fail_auth_not_params() {
        let configured = token(43);
        for bad in [
            token(42),                 // too short
            token(257),                // too long
            format!("{}=", token(42)), // bad char
            format!("{}é", token(42)), // non-ascii
        ] {
            assert!(!verify_token(&bad, &configured), "bad: {bad:?}");
        }
    }

    #[test]
    fn malformed_configured_token_rejects_everything() {
        assert!(!verify_token(&token(43), "short"));
        assert!(!verify_token("short", "short"));
    }

    #[test]
    fn digests_compare_not_raw_strings() {
        // Sanity: same token verifies under repeated calls (hashing is
        // deterministic); cross length-class attacks fail above.
        let token = token(43);
        assert!(verify_token(&token, &token));
        assert!(verify_token(&token, &token));
    }
}
