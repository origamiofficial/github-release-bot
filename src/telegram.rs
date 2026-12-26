//! Telegram Bot API 9.x models, message/keyboard builders, and HTTP client.

use serde::{Deserialize, Serialize};

use crate::consts::{
    ADD_CALLBACK, ADD_REPO_BTN, BACK_TO_MENU_BTN, CANCEL_BTN, CHECK_REPO_BTN, DELETE_REPO_EMOJI,
    FORWARD_OPERATION_PREFIX, MENU_CALLBACK, NEXT_BTN, NO_BTN, NO_WATCHED_REPOS_MESSAGE,
    PRERELEASES_ACTIVE, PRERELEASES_INACTIVE, PREVIOUS_BTN, PREVIOUS_OPERATION_PREFIX,
    SEE_ALL_CALLBACK, SEE_ALL_REPOS_BTN, SHOWING_ALL_REPOS_MESSAGE, YES_BTN,
};
use crate::db::UserWatchedRepo;
use crate::domain::{
    CallbackAction, ChatId, MessageId, build_github_release_url, is_valid_github_repo_url,
};
use crate::error::AppError;

/// Incoming Telegram Update object.
#[derive(Debug, Clone, Deserialize)]
pub struct Update {
    /// Update sequence identifier.
    #[serde(default)]
    pub update_id: i64,
    /// Incoming message update, if present.
    pub message: Option<Message>,
    /// Incoming inline keyboard callback query, if present.
    pub callback_query: Option<CallbackQuery>,
}

/// Incoming Telegram Message (subset of fields used by the bot).
#[derive(Debug, Clone, Deserialize)]
pub struct Message {
    /// Unique message identifier within the chat.
    pub message_id: i64,
    /// Sender metadata (used for group-chat authorization checks).
    #[serde(default)]
    pub from: Option<User>,
    /// Chat to which the message belongs.
    pub chat: Chat,
    /// UTF-8 text of the message, if present.
    pub text: Option<String>,
}

/// Compatible with Telegram Bot API `MaybeInaccessibleMessage`.
#[derive(Debug, Clone, Deserialize)]
pub struct MaybeInaccessibleMessage {
    /// Unique message identifier within the chat.
    pub message_id: i64,
    /// Chat to which the message belongs.
    pub chat: Chat,
}

/// Incoming Telegram CallbackQuery.
#[derive(Debug, Clone, Deserialize)]
pub struct CallbackQuery {
    /// Unique query identifier (used for `answerCallbackQuery`).
    pub id: String,
    /// Sender metadata.
    pub from: Option<User>,
    /// Message carrying the pressed inline button.
    pub message: Option<MaybeInaccessibleMessage>,
    /// Callback data payload (<= 64 bytes).
    pub data: Option<String>,
}

/// Minimal Telegram Chat object.
#[derive(Debug, Clone, Deserialize)]
pub struct Chat {
    /// Unique chat identifier (can be negative for groups/channels).
    pub id: i64,
}

/// Minimal Telegram User object.
#[derive(Debug, Clone, Deserialize)]
pub struct User {
    /// Unique user identifier.
    pub id: i64,
}

/// Modern Bot API 9.x `link_preview_options` object.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LinkPreviewOptions {
    /// Disables rich link preview cards.
    pub is_disabled: bool,
}

/// Inline keyboard button.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InlineKeyboardButton {
    /// Visible button text.
    pub text: String,
    /// HTTP URL opened when tapped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Data sent back in a `callback_query` update.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callback_data: Option<String>,
}

impl InlineKeyboardButton {
    /// Creates an inline URL button.
    #[must_use]
    pub fn url(text: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            url: Some(url.into()),
            callback_data: None,
        }
    }

    /// Creates an inline callback button.
    #[must_use]
    pub fn callback(text: impl Into<String>, data: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            url: None,
            callback_data: Some(data.into()),
        }
    }
}

/// Inline keyboard markup.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InlineKeyboardMarkup {
    /// Rows of inline keyboard buttons.
    pub inline_keyboard: Vec<Vec<InlineKeyboardButton>>,
}

/// Parameters for Telegram `sendMessage`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SendMessageParams {
    /// Target chat ID.
    pub chat_id: i64,
    /// Message text.
    pub text: String,
    /// Optional inline keyboard markup.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_markup: Option<InlineKeyboardMarkup>,
    /// Modern Bot API link preview control.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link_preview_options: Option<LinkPreviewOptions>,
}

impl SendMessageParams {
    /// Creates a plain text `sendMessage` request with link previews disabled.
    #[must_use]
    pub fn text(chat_id: ChatId, text: impl Into<String>) -> Self {
        Self {
            chat_id: chat_id.0,
            text: text.into(),
            reply_markup: None,
            link_preview_options: Some(LinkPreviewOptions { is_disabled: true }),
        }
    }

    /// Attaches an inline keyboard markup.
    #[must_use]
    pub fn with_markup(mut self, markup: InlineKeyboardMarkup) -> Self {
        self.reply_markup = Some(markup);
        self
    }
}

/// Parameters for Telegram `editMessageText`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct EditMessageTextParams {
    /// Target chat ID.
    pub chat_id: i64,
    /// Target message ID to edit.
    pub message_id: i64,
    /// Replacement text.
    pub text: String,
    /// Replacement inline keyboard markup.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_markup: Option<InlineKeyboardMarkup>,
    /// Modern Bot API link preview control.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link_preview_options: Option<LinkPreviewOptions>,
}

impl EditMessageTextParams {
    /// Creates an `editMessageText` request with link previews disabled.
    #[must_use]
    pub fn new(
        chat_id: ChatId,
        message_id: MessageId,
        text: impl Into<String>,
        markup: InlineKeyboardMarkup,
    ) -> Self {
        Self {
            chat_id: chat_id.0,
            message_id: message_id.0,
            text: text.into(),
            reply_markup: Some(markup),
            link_preview_options: Some(LinkPreviewOptions { is_disabled: true }),
        }
    }
}

/// Parameters for Telegram `answerCallbackQuery`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AnswerCallbackQueryParams {
    /// Callback query ID to acknowledge.
    pub callback_query_id: String,
}

/// Parameters for Telegram `getChatMember`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GetChatMemberParams {
    /// Target group/supergroup chat ID.
    pub chat_id: i64,
    /// User ID to check.
    pub user_id: i64,
}

/// Parameters for Telegram `setWebhook`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SetWebhookParams {
    /// Public HTTPS webhook URL.
    pub url: String,
    /// Optional secret token delivered in `X-Telegram-Bot-Api-Secret-Token`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret_token: Option<String>,
    /// Update types the bot consumes.
    pub allowed_updates: Vec<String>,
    /// Preserve pending updates on webhook reconfiguration.
    pub drop_pending_updates: bool,
}

/// Clamps `requested_page` to the valid 0-indexed range for `total_items` and `limit`.
#[must_use]
pub fn clamp_page(requested_page: usize, total_items: usize, limit: usize) -> usize {
    if total_items == 0 || limit == 0 {
        return 0;
    }
    let last_page = total_items.saturating_sub(1) / limit;
    requested_page.min(last_page)
}

/// Builds the main menu inline keyboard.
#[must_use]
pub fn build_start_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup {
        inline_keyboard: vec![
            vec![InlineKeyboardButton::callback(
                SEE_ALL_REPOS_BTN,
                SEE_ALL_CALLBACK,
            )],
            vec![InlineKeyboardButton::callback(ADD_REPO_BTN, ADD_CALLBACK)],
        ],
    }
}

/// Builds the "Add another?" Yes / No inline keyboard.
#[must_use]
pub fn build_add_another_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup {
        inline_keyboard: vec![vec![
            InlineKeyboardButton::callback(YES_BTN, ADD_CALLBACK),
            InlineKeyboardButton::callback(NO_BTN, MENU_CALLBACK),
        ]],
    }
}

/// Builds the Cancel button keyboard for the add-repo prompt.
#[must_use]
pub fn build_cancel_add_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup {
        inline_keyboard: vec![vec![InlineKeyboardButton::callback(
            CANCEL_BTN,
            MENU_CALLBACK,
        )]],
    }
}

/// Builds the paginated watched repository list text and inline keyboard.
#[must_use]
pub fn build_repos_list_view(
    repos: &[UserWatchedRepo],
    total_count: usize,
    page: usize,
    limit: usize,
) -> (&'static str, InlineKeyboardMarkup) {
    if total_count == 0 || repos.is_empty() {
        return (NO_WATCHED_REPOS_MESSAGE, build_add_another_keyboard());
    }

    let mut rows = Vec::with_capacity(repos.len().saturating_add(2));
    for repo in repos {
        let display_tag = if repo.notify_prerelease && !repo.latest_release_tag.is_empty() {
            repo.latest_release_tag.as_str()
        } else if !repo.stable_release_tag.is_empty() {
            repo.stable_release_tag.as_str()
        } else {
            repo.latest_release_tag.as_str()
        };

        let safe_repo_url = if is_valid_github_repo_url(&repo.url) {
            repo.url.trim_end_matches('/')
        } else {
            "https://github.com"
        };

        let release_button = if display_tag.is_empty() {
            InlineKeyboardButton::url("N/A", build_github_release_url(safe_repo_url, ""))
        } else {
            InlineKeyboardButton::url(
                display_tag,
                build_github_release_url(safe_repo_url, display_tag),
            )
        };

        let pre_label = if repo.notify_prerelease {
            PRERELEASES_ACTIVE
        } else {
            PRERELEASES_INACTIVE
        };

        let toggle_data = CallbackAction::TogglePrerelease {
            repo_id: repo.repo_id,
            enable: !repo.notify_prerelease,
            page,
        }
        .encode();

        let delete_data = CallbackAction::DeleteRepo {
            repo_id: repo.repo_id,
            page,
        }
        .encode();

        rows.push(vec![
            InlineKeyboardButton::url(&repo.name, safe_repo_url),
            release_button,
            InlineKeyboardButton::callback(pre_label, toggle_data),
            InlineKeyboardButton::callback(DELETE_REPO_EMOJI, delete_data),
        ]);
    }

    // Never push an empty pagination row (Telegram rejects empty rows).
    let mut pagination_row = Vec::with_capacity(2);
    if page > 0 {
        pagination_row.push(InlineKeyboardButton::callback(
            PREVIOUS_BTN,
            format!("{PREVIOUS_OPERATION_PREFIX}{}", page - 1),
        ));
    }
    if page.saturating_add(1).saturating_mul(limit) < total_count {
        pagination_row.push(InlineKeyboardButton::callback(
            NEXT_BTN,
            format!("{FORWARD_OPERATION_PREFIX}{}", page + 1),
        ));
    }
    if !pagination_row.is_empty() {
        rows.push(pagination_row);
    }

    rows.push(vec![InlineKeyboardButton::callback(
        BACK_TO_MENU_BTN,
        MENU_CALLBACK,
    )]);

    (
        SHOWING_ALL_REPOS_MESSAGE,
        InlineKeyboardMarkup {
            inline_keyboard: rows,
        },
    )
}

/// Builds a release or prerelease notification message.
#[must_use]
pub fn build_release_notification(
    chat_id: ChatId,
    repo_name: &str,
    repo_url: &str,
    tag: &str,
    is_prerelease: bool,
) -> SendMessageParams {
    let prefix = if is_prerelease { "pre" } else { "" };
    let text = format!("New {prefix}release: {repo_name} : {tag}");
    let markup = InlineKeyboardMarkup {
        inline_keyboard: vec![vec![InlineKeyboardButton::url(
            CHECK_REPO_BTN,
            build_github_release_url(repo_url, tag),
        )]],
    };
    SendMessageParams::text(chat_id, text).with_markup(markup)
}

/// Returns `true` when Telegram indicates the target chat permanently disappeared
/// or blocked the bot, so its subscriptions should be purged.
#[must_use]
pub fn is_permanent_chat_gone(status: u16, description: &str) -> bool {
    let lower = description.to_ascii_lowercase();
    (status == 403
        && (lower.contains("bot was blocked by the user")
            || lower.contains("user is deactivated")
            || lower.contains("bot was kicked")))
        || (status == 400
            && (lower.contains("chat not found") || lower.contains("peer_id_invalid")))
}

/// Abstract Telegram Bot API gateway for testability.
///
/// Intentionally omits `+ Send` bounds because Cloudflare Workers Wasm futures are `!Send`.
#[cfg_attr(
    not(any(target_arch = "wasm32", test)),
    expect(dead_code, reason = "used by wasm32 entrypoint and native tests")
)]
pub(crate) trait TelegramGateway {
    async fn send_message(&self, params: &SendMessageParams) -> Result<(), AppError>;
    async fn edit_message_text(&self, params: &EditMessageTextParams) -> Result<(), AppError>;
    async fn answer_callback_query(
        &self,
        params: &AnswerCallbackQueryParams,
    ) -> Result<(), AppError>;
    async fn is_chat_admin(&self, chat_id: ChatId, user_id: i64) -> Result<bool, AppError>;
    #[cfg_attr(
        not(target_arch = "wasm32"),
        expect(dead_code, reason = "used by wasm32 /setup-webhook endpoint")
    )]
    async fn set_webhook(&self, params: &SetWebhookParams) -> Result<(), AppError>;
}

#[cfg(target_arch = "wasm32")]
#[derive(Debug, Deserialize)]
struct TelegramApiResponse {
    ok: bool,
    error_code: Option<u16>,
    description: Option<String>,
    parameters: Option<TelegramResponseParams>,
    result: Option<serde_json::Value>,
}

#[cfg(target_arch = "wasm32")]
#[derive(Debug, Deserialize)]
struct ChatMemberResult {
    status: String,
}

#[cfg(target_arch = "wasm32")]
#[derive(Debug, Deserialize)]
struct TelegramResponseParams {
    retry_after: Option<u64>,
}

/// Production Cloudflare Workers Telegram Bot API client.
#[cfg(target_arch = "wasm32")]
pub struct WorkerTelegramClient {
    token: String,
}

#[cfg(target_arch = "wasm32")]
impl WorkerTelegramClient {
    /// Creates a new Telegram Bot API client.
    #[must_use]
    pub fn new(token: String) -> Self {
        Self { token }
    }

    fn scrub(&self, text: &str) -> String {
        crate::security::redact_secrets(text, &[self.token.as_str()])
    }

    async fn call_raw<T: Serialize>(
        &self,
        method: &str,
        payload: &T,
    ) -> Result<Option<serde_json::Value>, AppError> {
        let url = format!("https://api.telegram.org/bot{}/{method}", self.token);
        let body = serde_json::to_string(payload)?;

        let headers = worker::Headers::new();
        headers
            .set("Content-Type", "application/json")
            .map_err(|err| AppError::TelegramApi {
                status: 0,
                description: self.scrub(&err.to_string()),
                retry_after: None,
            })?;

        let mut init = worker::RequestInit::new();
        init.with_method(worker::Method::Post)
            .with_headers(headers)
            .with_body(Some(body.into()));

        let request =
            worker::Request::new_with_init(&url, &init).map_err(|err| AppError::TelegramApi {
                status: 0,
                description: self.scrub(&err.to_string()),
                retry_after: None,
            })?;
        let mut response = worker::Fetch::Request(request)
            .send()
            .await
            .map_err(|err| AppError::TelegramApi {
                status: 0,
                description: self.scrub(&err.to_string()),
                retry_after: None,
            })?;
        let http_status = response.status_code();
        let text = response.text().await.map_err(|err| AppError::TelegramApi {
            status: http_status,
            description: self.scrub(&err.to_string()),
            retry_after: None,
        })?;

        if let Ok(parsed) = serde_json::from_str::<TelegramApiResponse>(&text) {
            if parsed.ok {
                return Ok(parsed.result);
            }
            let status = parsed.error_code.unwrap_or(http_status);
            let description = self.scrub(&parsed.description.unwrap_or_else(|| text.clone()));
            let retry_after = parsed.parameters.and_then(|p| p.retry_after);
            return Err(AppError::TelegramApi {
                status,
                description,
                retry_after,
            });
        }

        if (200..300).contains(&http_status) {
            return Ok(None);
        }

        Err(AppError::TelegramApi {
            status: http_status,
            description: self.scrub(&text),
            retry_after: None,
        })
    }

    async fn call<T: Serialize>(&self, method: &str, payload: &T) -> Result<(), AppError> {
        let _ = self.call_raw(method, payload).await?;
        Ok(())
    }
}

#[cfg(target_arch = "wasm32")]
impl TelegramGateway for WorkerTelegramClient {
    async fn send_message(&self, params: &SendMessageParams) -> Result<(), AppError> {
        self.call("sendMessage", params).await
    }

    async fn edit_message_text(&self, params: &EditMessageTextParams) -> Result<(), AppError> {
        match self.call("editMessageText", params).await {
            Err(AppError::TelegramApi {
                status: 400,
                ref description,
                ..
            }) if description
                .to_ascii_lowercase()
                .contains("message is not modified") =>
            {
                Ok(())
            }
            other => other,
        }
    }

    async fn answer_callback_query(
        &self,
        params: &AnswerCallbackQueryParams,
    ) -> Result<(), AppError> {
        self.call("answerCallbackQuery", params).await
    }

    async fn is_chat_admin(&self, chat_id: ChatId, user_id: i64) -> Result<bool, AppError> {
        let params = GetChatMemberParams {
            chat_id: chat_id.0,
            user_id,
        };
        let Some(result) = self.call_raw("getChatMember", &params).await? else {
            return Ok(false);
        };
        let member: ChatMemberResult = serde_json::from_value(result)?;
        Ok(matches!(
            member.status.as_str(),
            "creator" | "administrator"
        ))
    }

    async fn set_webhook(&self, params: &SetWebhookParams) -> Result<(), AppError> {
        self.call("setWebhook", params).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::RepoDbId;

    #[test]
    fn clamp_page_handles_empty_and_out_of_range() {
        assert_eq!(clamp_page(3, 0, 5), 0);
        assert_eq!(clamp_page(3, 1, 5), 0);
        assert_eq!(clamp_page(5, 10, 5), 1);
        assert_eq!(clamp_page(2, 11, 5), 2);
        assert_eq!(clamp_page(0, 11, 5), 0);
    }

    #[test]
    fn repos_list_view_omits_empty_pagination_row_and_formats_buttons() {
        let repos = vec![UserWatchedRepo {
            repo_id: RepoDbId(42),
            name: "rust".to_owned(),
            url: "https://github.com/rust-lang/rust".to_owned(),
            stable_release_tag: "1.100.0".to_owned(),
            latest_release_tag: "1.101.0-beta.1".to_owned(),
            notify_prerelease: true,
        }];

        let (text, markup) = build_repos_list_view(&repos, 1, 0, 5);
        assert_eq!(text, SHOWING_ALL_REPOS_MESSAGE);
        // 1 repo row + 1 back-to-menu row (no empty pagination row)
        assert_eq!(markup.inline_keyboard.len(), 2);
        assert_eq!(markup.inline_keyboard[0].len(), 4);
        assert_eq!(markup.inline_keyboard[0][0].text, "rust");
        assert_eq!(markup.inline_keyboard[0][1].text, "1.101.0-beta.1");
        assert_eq!(markup.inline_keyboard[0][2].text, PRERELEASES_ACTIVE);
        assert_eq!(
            markup.inline_keyboard[0][2].callback_data.as_deref(),
            Some("FLOP_F_0_42")
        );
        assert_eq!(
            markup.inline_keyboard[0][3].callback_data.as_deref(),
            Some("DEL_0_42")
        );
    }

    #[test]
    fn detects_permanent_chat_gone_errors() {
        assert!(is_permanent_chat_gone(
            403,
            "Forbidden: bot was blocked by the user"
        ));
        assert!(is_permanent_chat_gone(
            403,
            "Forbidden: user is deactivated"
        ));
        assert!(is_permanent_chat_gone(400, "Bad Request: chat not found"));
        assert!(is_permanent_chat_gone(400, "Bad Request: PEER_ID_INVALID"));
        assert!(!is_permanent_chat_gone(429, "Too Many Requests"));
        assert!(!is_permanent_chat_gone(500, "Internal Server Error"));
    }

    #[test]
    fn release_notification_matches_stable_and_prerelease_copy() {
        let stable = build_release_notification(
            ChatId(100),
            "rust",
            "https://github.com/rust-lang/rust",
            "1.101.0",
            false,
        );
        assert_eq!(stable.text, "New release: rust : 1.101.0");

        let pre = build_release_notification(
            ChatId(100),
            "rust",
            "https://github.com/rust-lang/rust",
            "1.102.0-beta.1",
            true,
        );
        assert_eq!(pre.text, "New prerelease: rust : 1.102.0-beta.1");
        let pre_url = pre
            .reply_markup
            .as_ref()
            .and_then(|m| m.inline_keyboard[0][0].url.as_deref());
        assert_eq!(
            pre_url,
            Some("https://github.com/rust-lang/rust/releases/tag/1.102.0-beta.1")
        );
    }

    #[test]
    fn encodes_release_tags_and_rejects_untrusted_repo_urls() {
        let notif = build_release_notification(
            ChatId(100),
            "repo",
            "https://evil.example/org/repo",
            "v1.0#frag/../../x",
            false,
        );
        let url = notif
            .reply_markup
            .as_ref()
            .and_then(|m| m.inline_keyboard[0][0].url.as_deref());
        assert_eq!(
            url,
            Some("https://github.com/releases/tag/v1.0%23frag%2F..%2F..%2Fx")
        );

        let repos = vec![UserWatchedRepo {
            repo_id: RepoDbId(1),
            name: "repo".to_owned(),
            url: "https://evil.example/org/repo".to_owned(),
            stable_release_tag: "v1.0%20beta".to_owned(),
            latest_release_tag: "v1.0%20beta".to_owned(),
            notify_prerelease: false,
        }];
        let (_, markup) = build_repos_list_view(&repos, 1, 0, 5);
        assert_eq!(
            markup.inline_keyboard[0][0].url.as_deref(),
            Some("https://github.com")
        );
        assert_eq!(
            markup.inline_keyboard[0][1].url.as_deref(),
            Some("https://github.com/releases/tag/v1.0%2520beta")
        );
    }
}
