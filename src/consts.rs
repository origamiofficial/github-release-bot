//! Static UI copy, callback prefixes, and Free-tier budget constants.

/// Inline button label to view watched repositories.
pub const SEE_ALL_REPOS_BTN: &str = "See all repos";
/// Inline button label to add a new repository.
pub const ADD_REPO_BTN: &str = "Add a repo";

/// Prompt sent on `/start` and when returning to the main menu.
pub const START_MESSAGE: &str = "Pick one of the options below";
/// Reply sent when receiving unrecognized text outside the add-repo state.
pub const UNKNOWN_COMMAND_MESSAGE: &str =
    "Sorry, I don't understand. Please pick one of the valid options.";

/// Prompt shown when entering the add-repo flow.
pub const SHOWING_ADD_REPO_MESSAGE: &str = "Send a message containing your repo in one of the following formats: user/repo, https://github.com/user/repo";
/// Cancel button label during the add-repo flow.
pub const CANCEL_BTN: &str = "Cancel";
/// Reply when submitted text cannot be parsed as a valid GitHub repository.
pub const INVALID_REPO_MESSAGE: &str = "Error: Invalid repo. Send a message containing your repo in one of the following formats: user/repo, https://github.com/user/repo";

/// Header shown above the user's watched repository list.
pub const SHOWING_ALL_REPOS_MESSAGE: &str = "Here's all your added repos with their releases. The third button being active means you will be notified of prereleases for the repo.";
/// Header shown when the user watches zero repositories.
pub const NO_WATCHED_REPOS_MESSAGE: &str = "There are no watched repos. Add one?";

/// Delete button label.
pub const DELETE_REPO_EMOJI: &str = "🗑️";
/// Prerelease notifications enabled label.
pub const PRERELEASES_ACTIVE: &str = "Pre: ✔️";
/// Prerelease notifications disabled label.
pub const PRERELEASES_INACTIVE: &str = "Pre: ❌";

/// Confirmation button labels.
pub const YES_BTN: &str = "Yes";
pub const NO_BTN: &str = "No";

/// Reply when a repository with releases is added.
pub const ADDED_REPO_SUCCESSFULLY: &str = "Repo added successfully. Add another?";
/// Reply when a repository with no published releases yet is added.
pub const ADDED_REPO_NO_RELEASES: &str = "Repo added successfully but it has no releases. I will ping you when there is one. Add another?";
/// Reply when the user already watches the submitted repository.
pub const REPO_EXISTS_MESSAGE: &str = "Repo already exists in your watched list. Try another?";
/// Reply when GitHub cannot find the submitted repository.
pub const REPO_NOT_FOUND_MESSAGE: &str = "I could not find the repo. Try again?";
/// Reply when a non-administrator attempts to mutate a group chat's subscriptions.
pub const GROUP_ADMIN_ONLY_MESSAGE: &str =
    "Only group administrators can manage watched repositories in this chat.";
/// Reply when a chat hits the per-chat subscription cap.
pub const REPO_LIMIT_REACHED_MESSAGE: &str = "You have reached the maximum number of watched repositories for this chat. Delete one before adding another.";
/// Reply when the bot hits its global unique repository capacity.
pub const GLOBAL_REPO_LIMIT_MESSAGE: &str =
    "The bot has reached its global repository capacity. Please try again later.";
/// Reply when a chat exceeds its per-minute action rate limit.
pub const RATE_LIMITED_MESSAGE: &str =
    "Too many requests. Please wait a moment before trying again.";

/// URL button label on release notification messages.
pub const CHECK_REPO_BTN: &str = "Check it out";
/// Button label to return to the main menu.
pub const BACK_TO_MENU_BTN: &str = "Back to Menu";
/// Pagination button labels.
pub const PREVIOUS_BTN: &str = "Previous";
pub const NEXT_BTN: &str = "Next";

/// Exact token-mismatch response matching Go `release-bot`.
pub const INCORRECT_TOKEN_ERROR: &str = "update: incorrect token";
/// Exact success response for `/updateRepos` matching Go `release-bot`.
pub const REPOS_UPDATED_OK: &str = "Repos updated successfully with no funky business";

/// Tailored `/about` message for this pure-Rust Cloudflare Workers + D1 bot.
pub const ABOUT_MESSAGE: &str = "github-release-bot — a blazing-fast GitHub release notification Telegram bot written in pure Rust and powered by Cloudflare Workers & D1.\nInspired by chofnar/release-bot with normalized storage, batched GraphQL polling, and cursor-based fan-out for high scale.";

/// Callback data literals and prefixes.
pub const SEE_ALL_CALLBACK: &str = "1";
pub const ADD_CALLBACK: &str = "2";
pub const MENU_CALLBACK: &str = "101";
pub const FLIP_OPERATION_PREFIX: &str = "FLOP_";
pub const DELETE_OPERATION_PREFIX: &str = "DEL_";
pub const PREVIOUS_OPERATION_PREFIX: &str = "PRV_";
pub const FORWARD_OPERATION_PREFIX: &str = "FWD_";

/// Safe IEEE-754 integer strictly less than every valid Telegram `chat_id`.
/// Used as the initial `cursor_chat_id` for notification fan-out jobs so values
/// round-trip exactly across the JS/Wasm D1 boundary.
pub const MIN_CURSOR_CHAT_ID: i64 = -9_000_000_000_000_000;

/// Hard outbound HTTP subrequest ceiling per Worker invocation on Cloudflare Free Plan (50 max).
pub const MAX_SUBREQUEST_BUDGET: usize = 45;

/// Maximum byte length allowed for admin/webhook secret tokens.
pub const MAX_ADMIN_TOKEN_BYTES: usize = 256;
/// Maximum byte length allowed for incoming Telegram webhook JSON payloads (256 KiB).
pub const MAX_WEBHOOK_BODY_BYTES: usize = 262_144;

/// Default values for runtime configuration vars.
pub const DEFAULT_PAGE_LIMIT: usize = 5;
pub const DEFAULT_GQL_BATCH_SIZE: usize = 50;
pub const DEFAULT_MAX_GQL_BATCHES_PER_RUN: usize = 1;
pub const DEFAULT_MAX_NOTIFICATIONS_PER_RUN: usize = 35;
pub const DEFAULT_MIN_POLL_INTERVAL_SECS: i64 = 900;
pub const DEFAULT_MAX_SUBS_PER_CHAT: usize = 50;
pub const DEFAULT_MAX_TOTAL_REPOS: usize = 10_000;

/// Per-chat fixed-window rate limit parameters.
pub const USER_RATE_LIMIT_WINDOW_SECS: i64 = 60;
pub const USER_RATE_LIMIT_MAX_ACTIONS: u32 = 15;

/// Sync cycle coordination, queue bounds, and retry/backoff tuning.
pub const SYNC_LEASE_DURATION_SECS: i64 = 55;
pub const REPO_NOTIFY_COOLDOWN_SECS: i64 = 300;
pub const MAX_PENDING_JOBS: usize = 1_000;
pub const JOB_TTL_SECS: i64 = 86_400;
pub const MAX_JOBS_FETCHED_PER_RUN: usize = 35;
pub const NOTIFICATION_WAVE_SIZE: usize = 5;
pub const DEFAULT_RETRY_AFTER_SECS: i64 = 30;
pub const MAX_TRANSIENT_JOB_RETRIES: u32 = 3;
pub const MAX_PURGE_REPOS_PER_RUN: usize = 25;
pub const MAX_D1_OPS_PER_RUN: usize = 30;
pub const USER_PRUNE_AGE_SECS: i64 = 86_400;

/// Maximum length (in bytes) of Telegram callback_data payloads.
pub const MAX_CALLBACK_DATA_BYTES: usize = 64;
