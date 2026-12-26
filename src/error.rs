//! Typed error definitions for `github-release-bot`.

use thiserror::Error;

/// Unified application error returned by storage, API gateways, and handlers.
#[derive(Debug, Error)]
pub enum AppError {
    /// Error from the backing database layer.
    #[error("database error: {0}")]
    Database(String),

    /// Error returned by the GitHub GraphQL API.
    #[error("github api error: {0}")]
    GitHubApi(String),

    /// Error returned by the Telegram Bot API.
    #[error("telegram api error ({status}): {description}")]
    TelegramApi {
        /// HTTP status code (or Telegram error code when available).
        status: u16,
        /// Human-readable description from Telegram.
        description: String,
        /// Optional retry-after delay in seconds on HTTP 429.
        retry_after: Option<u64>,
    },

    /// JSON serialization or deserialization failure.
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    /// Missing or invalid runtime configuration.
    #[error("configuration error: {0}")]
    Config(String),

    /// Request failed authentication.
    #[error("unauthorized")]
    Unauthorized,
}

#[cfg(target_arch = "wasm32")]
impl From<worker::Error> for AppError {
    fn from(err: worker::Error) -> Self {
        Self::Database(err.to_string())
    }
}
