//! Constant-time secret verification and secret-redaction helpers.

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::consts::MAX_ADMIN_TOKEN_BYTES;

/// Compares two secrets in constant time by hashing both to fixed 32-byte SHA-256 digests.
///
/// Always fails closed when `expected` is empty so unconfigured secrets never match.
#[must_use]
pub fn constant_time_eq(provided: &str, expected: &str) -> bool {
    if expected.is_empty() {
        return false;
    }

    let provided_hash = Sha256::digest(provided.as_bytes());
    let expected_hash = Sha256::digest(expected.as_bytes());

    bool::from(provided_hash.as_slice().ct_eq(expected_hash.as_slice()))
}

/// Validates the `X-Telegram-Bot-Api-Secret-Token` header for the tokenless `/webhook` route.
///
/// Fails closed when `expected_webhook_secret` is missing/empty or when the header
/// exceeds [`MAX_ADMIN_TOKEN_BYTES`].
#[must_use]
pub fn verify_webhook_secret_header(
    secret_header: Option<&str>,
    expected_webhook_secret: Option<&str>,
) -> bool {
    let Some(expected_secret) = expected_webhook_secret.filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(header) = secret_header else {
        return false;
    };
    if header.len() > MAX_ADMIN_TOKEN_BYTES {
        return false;
    }
    constant_time_eq(header, expected_secret)
}

/// Validates an incoming Telegram webhook request on `/bot/:token`.
///
/// Rejects oversized tokens before hashing. Always verifies the URL path token
/// against `expected_bot_token`. When `expected_webhook_secret` is configured
/// and non-empty, also requires a matching `X-Telegram-Bot-Api-Secret-Token` header.
#[must_use]
pub fn verify_webhook_auth(
    path_token: &str,
    expected_bot_token: &str,
    secret_header: Option<&str>,
    expected_webhook_secret: Option<&str>,
) -> bool {
    if path_token.len() > MAX_ADMIN_TOKEN_BYTES {
        return false;
    }
    if !constant_time_eq(path_token, expected_bot_token) {
        return false;
    }

    match expected_webhook_secret {
        Some(expected_secret) if !expected_secret.is_empty() => {
            verify_webhook_secret_header(secret_header, Some(expected_secret))
        }
        _ => true,
    }
}

/// Replaces known secret values and Telegram bot token URL segments with `[REDACTED]`.
#[must_use]
pub fn redact_secrets(input: &str, secrets: &[&str]) -> String {
    let mut output = input.to_owned();
    for secret in secrets {
        if !secret.is_empty() && output.contains(secret) {
            output = output.replace(secret, "[REDACTED]");
        }
    }
    redact_telegram_bot_url_tokens(&output)
}

/// Scans for `/bot<digits>:<token>` path segments (e.g., `api.telegram.org/bot123:abc/sendMessage`)
/// and replaces the token portion with `[REDACTED]`.
fn redact_telegram_bot_url_tokens(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(pos) = rest.find("/bot") {
        let after_prefix = &rest[pos + 4..];
        let token_len = match match_bot_token_len(after_prefix) {
            Some(len) => len,
            None => {
                result.push_str(&rest[..pos + 4]);
                rest = after_prefix;
                continue;
            }
        };

        result.push_str(&rest[..pos + 4]);
        result.push_str("[REDACTED]");
        rest = &after_prefix[token_len..];
    }

    result.push_str(rest);
    result
}

fn match_bot_token_len(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 || i >= bytes.len() || bytes[i] != b':' {
        return None;
    }
    i += 1; // skip ':'
    let secret_start = i;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_')) {
        i += 1;
    }
    if i == secret_start {
        return None;
    }
    Some(i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_eq_matches_identical_secrets() {
        assert!(constant_time_eq("super-secret-123", "super-secret-123"));
    }

    #[test]
    fn constant_time_eq_rejects_mismatched_and_different_lengths() {
        assert!(!constant_time_eq("wrong", "super-secret-123"));
        assert!(!constant_time_eq("super-secret-12", "super-secret-123"));
        assert!(!constant_time_eq("super-secret-1234", "super-secret-123"));
    }

    #[test]
    fn constant_time_eq_fails_closed_when_expected_is_empty() {
        assert!(!constant_time_eq("", ""));
        assert!(!constant_time_eq("anything", ""));
    }

    #[test]
    fn verify_webhook_secret_header_fails_closed_and_caps_length() {
        assert!(!verify_webhook_secret_header(Some("sec"), None));
        assert!(!verify_webhook_secret_header(Some("sec"), Some("")));
        assert!(!verify_webhook_secret_header(None, Some("sec")));
        assert!(!verify_webhook_secret_header(Some("bad"), Some("sec")));
        assert!(verify_webhook_secret_header(Some("sec"), Some("sec")));

        let oversized = "a".repeat(MAX_ADMIN_TOKEN_BYTES + 1);
        assert!(!verify_webhook_secret_header(
            Some(&oversized),
            Some(&oversized)
        ));
    }

    #[test]
    fn verify_webhook_auth_enforces_path_header_and_length() {
        assert!(verify_webhook_auth("bot-tok", "bot-tok", None, None));
        assert!(verify_webhook_auth("bot-tok", "bot-tok", None, Some("")));
        assert!(!verify_webhook_auth("wrong-tok", "bot-tok", None, None));
        assert!(verify_webhook_auth(
            "bot-tok",
            "bot-tok",
            Some("hdr-sec"),
            Some("hdr-sec")
        ));
        assert!(!verify_webhook_auth(
            "bot-tok",
            "bot-tok",
            None,
            Some("hdr-sec")
        ));
        assert!(!verify_webhook_auth(
            "bot-tok",
            "bot-tok",
            Some("bad-sec"),
            Some("hdr-sec")
        ));

        let oversized = "x".repeat(MAX_ADMIN_TOKEN_BYTES + 1);
        assert!(!verify_webhook_auth(&oversized, &oversized, None, None));
        assert!(!verify_webhook_auth(
            "bot-tok",
            "bot-tok",
            Some(&oversized),
            Some(&oversized)
        ));
    }

    #[test]
    fn redact_secrets_strips_explicit_secrets_and_telegram_urls() {
        let input = "failed POST https://api.telegram.org/bot123456:AAH-Secret_99/sendMessage with token gh_tok_abc";
        let redacted = redact_secrets(input, &["gh_tok_abc", ""]);
        assert_eq!(
            redacted,
            "failed POST https://api.telegram.org/bot[REDACTED]/sendMessage with token [REDACTED]"
        );
        assert!(!redacted.contains("AAH-Secret_99"));
        assert!(!redacted.contains("gh_tok_abc"));

        let direct = "echoed raw-bot-token in error /bot/other";
        assert_eq!(
            redact_secrets(direct, &["raw-bot-token"]),
            "echoed [REDACTED] in error /bot/other"
        );
    }
}
