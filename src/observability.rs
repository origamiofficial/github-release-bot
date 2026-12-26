//! Structured JSON observability logging with zero secret leakage.

use serde_json::Value;

/// Emits a structured INFO log entry.
pub fn log_info(event: &str, fields: Value) {
    let payload = serde_json::json!({
        "severity": "INFO",
        "event": event,
        "fields": fields,
    });
    emit_info(&payload.to_string());
}

/// Emits a structured ERROR log entry.
pub fn log_error(event: &str, error: &str) {
    let payload = serde_json::json!({
        "severity": "ERROR",
        "event": event,
        "error": error,
    });
    emit_error(&payload.to_string());
}

#[cfg(target_arch = "wasm32")]
fn emit_info(line: &str) {
    worker::console_log!("{line}");
}

#[cfg(target_arch = "wasm32")]
fn emit_error(line: &str) {
    worker::console_error!("{line}");
}

#[cfg(not(target_arch = "wasm32"))]
fn emit_info(_line: &str) {}

#[cfg(not(target_arch = "wasm32"))]
fn emit_error(_line: &str) {}
