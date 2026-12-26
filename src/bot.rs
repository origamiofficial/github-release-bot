//! Core Telegram update router and subrequest-budgeted sync/fan-out engine.

use std::collections::BTreeSet;

use futures_util::stream::{self, StreamExt};
use serde::Serialize;

use crate::consts::{
    ABOUT_MESSAGE, ADDED_REPO_NO_RELEASES, ADDED_REPO_SUCCESSFULLY, DEFAULT_RETRY_AFTER_SECS,
    GLOBAL_REPO_LIMIT_MESSAGE, GROUP_ADMIN_ONLY_MESSAGE, INVALID_REPO_MESSAGE, MAX_D1_OPS_PER_RUN,
    MAX_JOBS_FETCHED_PER_RUN, MAX_SUBREQUEST_BUDGET, MAX_TRANSIENT_JOB_RETRIES,
    NOTIFICATION_WAVE_SIZE, RATE_LIMITED_MESSAGE, REPO_EXISTS_MESSAGE, REPO_LIMIT_REACHED_MESSAGE,
    REPO_NOT_FOUND_MESSAGE, REPO_NOTIFY_COOLDOWN_SECS, SHOWING_ADD_REPO_MESSAGE, START_MESSAGE,
    SYNC_LEASE_DURATION_SECS, UNKNOWN_COMMAND_MESSAGE, USER_RATE_LIMIT_MAX_ACTIONS,
    USER_RATE_LIMIT_WINDOW_SECS,
};
use crate::db::{NewReleaseNotification, RepositoryStore, StoredRepoState, SubscribeOutcome};
use crate::domain::{CallbackAction, ChatId, MessageId, RepoDbId, RepoSlug};
use crate::error::AppError;
use crate::github::{GitHubGateway, GitHubRepoInfo, RepoCheckOutcome, RepoPollTarget};
use crate::telegram::{
    AnswerCallbackQueryParams, EditMessageTextParams, SendMessageParams, TelegramGateway, Update,
    build_add_another_keyboard, build_cancel_add_keyboard, build_release_notification,
    build_repos_list_view, build_start_keyboard, is_permanent_chat_gone,
};

/// Tuning parameters for incoming Telegram message and callback handling.
#[derive(Debug, Clone, Copy)]
pub struct BotConfig {
    /// Repositories rendered per page in "See all repos".
    pub page_limit: usize,
    /// Maximum repositories a single chat may watch.
    pub max_subs_per_chat: usize,
    /// Maximum unique repositories watched globally.
    pub max_total_repos: usize,
}

/// Tuning parameters for a single Cron or `/updateRepos` sync cycle.
#[derive(Debug, Clone, Copy)]
pub struct SyncConfig {
    /// Number of repositories packed into one aliased GraphQL query.
    pub gql_batch_size: usize,
    /// Maximum GraphQL batch subrequests per invocation.
    pub max_gql_batches_per_run: usize,
    /// Maximum Telegram notification subrequests per invocation.
    pub max_notifications_per_run: usize,
    /// Minimum seconds between successive GitHub polls of the same repository.
    pub min_poll_interval_secs: i64,
}

/// A newly detected GitHub release worthy of queuing a notification job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedRelease {
    /// GitHub GraphQL release node ID.
    pub id: String,
    /// Release tag name.
    pub tag_name: String,
    /// Whether this release is marked as a prerelease.
    pub is_prerelease: bool,
}

/// Summary report emitted by [`run_sync_cycle`].
#[derive(Debug, Default, Clone, Serialize)]
pub struct SyncReport {
    /// Total unique repositories checked against GitHub GraphQL.
    pub repos_checked: usize,
    /// Repositories automatically removed because GitHub returned `NOT_FOUND` or non-public.
    pub repos_removed: usize,
    /// New cursor-based notification jobs queued.
    pub jobs_created: usize,
    /// Telegram release notifications successfully delivered.
    pub notifications_sent: usize,
    /// Chats automatically purged due to Telegram 403/400 permanent delivery errors.
    pub chats_purged: usize,
    /// Non-fatal errors recorded during polling or delivery.
    pub errors: Vec<String>,
}

/// Handles an incoming Telegram webhook update (message or callback query).
#[cfg_attr(
    not(any(target_arch = "wasm32", test)),
    expect(dead_code, reason = "used by wasm32 entrypoint and native tests")
)]
pub(crate) async fn handle_telegram_update<S, G, T>(
    store: &S,
    github: &G,
    telegram: &T,
    update: Update,
    config: BotConfig,
    now_ts: i64,
) -> Result<(), AppError>
where
    S: RepositoryStore,
    G: GitHubGateway,
    T: TelegramGateway,
{
    if let Some(message) = update.message {
        let Some(text) = message.text else {
            return Ok(());
        };
        let chat_id = ChatId(message.chat.id);
        let sender_id = message.from.map(|u| u.id);
        handle_text_message(
            store, github, telegram, chat_id, sender_id, &text, config, now_ts,
        )
        .await?;
        return Ok(());
    }

    if let Some(query) = update.callback_query {
        // Always answer callback query so Telegram dismisses the loading indicator.
        let _ = telegram
            .answer_callback_query(&AnswerCallbackQueryParams {
                callback_query_id: query.id,
            })
            .await;

        let Some(msg) = query.message else {
            return Ok(());
        };
        let Some(data) = query.data else {
            return Ok(());
        };
        let Some(action) = CallbackAction::parse(&data) else {
            return Ok(());
        };

        let chat_id = ChatId(msg.chat.id);
        let sender_id = query.from.map(|u| u.id);
        let message_id = MessageId(msg.message_id);
        handle_callback_action(
            store, telegram, chat_id, sender_id, message_id, action, config, now_ts,
        )
        .await?;
    }

    Ok(())
}

#[cfg_attr(
    not(any(target_arch = "wasm32", test)),
    expect(dead_code, reason = "used by wasm32 entrypoint and native tests")
)]
async fn is_authorized_for_chat_mutation<T: TelegramGateway>(
    telegram: &T,
    chat_id: ChatId,
    sender_id: Option<i64>,
) -> Result<bool, AppError> {
    if chat_id.0 >= 0 {
        return Ok(true);
    }
    let Some(user_id) = sender_id else {
        return Ok(false);
    };
    telegram.is_chat_admin(chat_id, user_id).await
}

#[cfg_attr(
    not(any(target_arch = "wasm32", test)),
    expect(dead_code, reason = "used by wasm32 entrypoint and native tests")
)]
async fn check_user_rate_limit<S: RepositoryStore, T: TelegramGateway>(
    store: &S,
    telegram: &T,
    chat_id: ChatId,
    now_ts: i64,
) -> Result<bool, AppError> {
    let allowed = store
        .check_and_record_rate_limit(
            chat_id,
            now_ts,
            USER_RATE_LIMIT_WINDOW_SECS,
            USER_RATE_LIMIT_MAX_ACTIONS,
        )
        .await?;
    if !allowed {
        let _ = telegram
            .send_message(&SendMessageParams::text(chat_id, RATE_LIMITED_MESSAGE))
            .await;
    }
    Ok(allowed)
}

#[cfg_attr(
    not(any(target_arch = "wasm32", test)),
    expect(dead_code, reason = "used by wasm32 entrypoint and native tests")
)]
#[expect(
    clippy::too_many_arguments,
    reason = "internal handler passes explicit per-request dependencies and config"
)]
async fn handle_text_message<S, G, T>(
    store: &S,
    github: &G,
    telegram: &T,
    chat_id: ChatId,
    sender_id: Option<i64>,
    raw_text: &str,
    config: BotConfig,
    now_ts: i64,
) -> Result<(), AppError>
where
    S: RepositoryStore,
    G: GitHubGateway,
    T: TelegramGateway,
{
    let trimmed = raw_text.trim();
    let user_id = sender_id.unwrap_or(0);

    if is_command(trimmed, "/start") {
        if !is_authorized_for_chat_mutation(telegram, chat_id, sender_id).await? {
            telegram
                .send_message(&SendMessageParams::text(chat_id, GROUP_ADMIN_ONLY_MESSAGE))
                .await?;
            return Ok(());
        }
        if !check_user_rate_limit(store, telegram, chat_id, now_ts).await? {
            return Ok(());
        }
        store.set_awaiting_add(chat_id, user_id, false).await?;
        telegram
            .send_message(
                &SendMessageParams::text(chat_id, START_MESSAGE)
                    .with_markup(build_start_keyboard()),
            )
            .await?;
        return Ok(());
    }

    if is_command(trimmed, "/about") {
        telegram
            .send_message(&SendMessageParams::text(chat_id, ABOUT_MESSAGE))
            .await?;
        return Ok(());
    }

    let awaiting = store.is_awaiting_add(chat_id, user_id).await?;
    if !awaiting {
        // Avoid spamming group chats on ordinary non-command conversation.
        if chat_id.0 < 0 {
            return Ok(());
        }
        telegram
            .send_message(&SendMessageParams::text(chat_id, UNKNOWN_COMMAND_MESSAGE))
            .await?;
        telegram
            .send_message(
                &SendMessageParams::text(chat_id, START_MESSAGE)
                    .with_markup(build_start_keyboard()),
            )
            .await?;
        return Ok(());
    }

    if !is_authorized_for_chat_mutation(telegram, chat_id, sender_id).await? {
        return Ok(());
    }
    if !check_user_rate_limit(store, telegram, chat_id, now_ts).await? {
        return Ok(());
    }

    let Some(slug) = RepoSlug::parse(trimmed) else {
        telegram
            .send_message(&SendMessageParams::text(chat_id, INVALID_REPO_MESSAGE))
            .await?;
        return Ok(());
    };

    // Always exit awaiting_add after processing a candidate slug so the state is never sticky.
    store.set_awaiting_add(chat_id, user_id, false).await?;

    // Check per-chat cap before spending a GitHub GraphQL lookup.
    if store.count_user_repos(chat_id).await? >= config.max_subs_per_chat {
        telegram
            .send_message(&SendMessageParams::text(
                chat_id,
                REPO_LIMIT_REACHED_MESSAGE,
            ))
            .await?;
        return Ok(());
    }

    let info = match github.fetch_repo(&slug).await? {
        RepoCheckOutcome::Resolved(info) => info,
        RepoCheckOutcome::NotFound | RepoCheckOutcome::TransientError(_) => {
            telegram
                .send_message(
                    &SendMessageParams::text(chat_id, REPO_NOT_FOUND_MESSAGE)
                        .with_markup(build_add_another_keyboard()),
                )
                .await?;
            return Ok(());
        }
    };

    let has_releases = info.latest_release.is_some() || info.stable_release.is_some();
    let reply_text = match store
        .subscribe_repo(
            chat_id,
            &info,
            config.max_subs_per_chat,
            config.max_total_repos,
        )
        .await?
    {
        SubscribeOutcome::AlreadyExists => REPO_EXISTS_MESSAGE,
        SubscribeOutcome::Added if has_releases => ADDED_REPO_SUCCESSFULLY,
        SubscribeOutcome::Added => ADDED_REPO_NO_RELEASES,
        SubscribeOutcome::ChatLimitReached => REPO_LIMIT_REACHED_MESSAGE,
        SubscribeOutcome::GlobalLimitReached => GLOBAL_REPO_LIMIT_MESSAGE,
        SubscribeOutcome::RepoDeleted => REPO_NOT_FOUND_MESSAGE,
    };

    telegram
        .send_message(
            &SendMessageParams::text(chat_id, reply_text).with_markup(build_add_another_keyboard()),
        )
        .await?;

    Ok(())
}

#[cfg_attr(
    not(any(target_arch = "wasm32", test)),
    expect(dead_code, reason = "used by wasm32 entrypoint and native tests")
)]
#[expect(
    clippy::too_many_arguments,
    reason = "internal handler passes explicit per-request dependencies and config"
)]
async fn handle_callback_action<S, T>(
    store: &S,
    telegram: &T,
    chat_id: ChatId,
    sender_id: Option<i64>,
    message_id: MessageId,
    action: CallbackAction,
    config: BotConfig,
    now_ts: i64,
) -> Result<(), AppError>
where
    S: RepositoryStore,
    T: TelegramGateway,
{
    let user_id = sender_id.unwrap_or(0);

    match action {
        CallbackAction::SeeAll { page } => {
            render_repos_page(
                store,
                telegram,
                chat_id,
                message_id,
                config.page_limit,
                page,
            )
            .await?;
        }
        CallbackAction::StartAdd => {
            if !is_authorized_for_chat_mutation(telegram, chat_id, sender_id).await? {
                telegram
                    .send_message(&SendMessageParams::text(chat_id, GROUP_ADMIN_ONLY_MESSAGE))
                    .await?;
                return Ok(());
            }
            if !check_user_rate_limit(store, telegram, chat_id, now_ts).await? {
                return Ok(());
            }
            store.set_awaiting_add(chat_id, user_id, true).await?;
            telegram
                .edit_message_text(&EditMessageTextParams::new(
                    chat_id,
                    message_id,
                    SHOWING_ADD_REPO_MESSAGE,
                    build_cancel_add_keyboard(),
                ))
                .await?;
        }
        CallbackAction::BackToMenu => {
            if !is_authorized_for_chat_mutation(telegram, chat_id, sender_id).await? {
                telegram
                    .send_message(&SendMessageParams::text(chat_id, GROUP_ADMIN_ONLY_MESSAGE))
                    .await?;
                return Ok(());
            }
            if !check_user_rate_limit(store, telegram, chat_id, now_ts).await? {
                return Ok(());
            }
            store.set_awaiting_add(chat_id, user_id, false).await?;
            telegram
                .edit_message_text(&EditMessageTextParams::new(
                    chat_id,
                    message_id,
                    START_MESSAGE,
                    build_start_keyboard(),
                ))
                .await?;
        }
        CallbackAction::TogglePrerelease {
            repo_id,
            enable,
            page,
        } => {
            if !is_authorized_for_chat_mutation(telegram, chat_id, sender_id).await? {
                telegram
                    .send_message(&SendMessageParams::text(chat_id, GROUP_ADMIN_ONLY_MESSAGE))
                    .await?;
                return Ok(());
            }
            if !check_user_rate_limit(store, telegram, chat_id, now_ts).await? {
                return Ok(());
            }
            store
                .set_notify_prerelease(chat_id, repo_id, enable)
                .await?;
            render_repos_page(
                store,
                telegram,
                chat_id,
                message_id,
                config.page_limit,
                page,
            )
            .await?;
        }
        CallbackAction::DeleteRepo { repo_id, page } => {
            if !is_authorized_for_chat_mutation(telegram, chat_id, sender_id).await? {
                telegram
                    .send_message(&SendMessageParams::text(chat_id, GROUP_ADMIN_ONLY_MESSAGE))
                    .await?;
                return Ok(());
            }
            if !check_user_rate_limit(store, telegram, chat_id, now_ts).await? {
                return Ok(());
            }
            store.unsubscribe_repo(chat_id, repo_id).await?;
            render_repos_page(
                store,
                telegram,
                chat_id,
                message_id,
                config.page_limit,
                page,
            )
            .await?;
        }
    }

    Ok(())
}

#[cfg_attr(
    not(any(target_arch = "wasm32", test)),
    expect(dead_code, reason = "used by wasm32 entrypoint and native tests")
)]
async fn render_repos_page<S, T>(
    store: &S,
    telegram: &T,
    chat_id: ChatId,
    message_id: MessageId,
    page_limit: usize,
    requested_page: usize,
) -> Result<(), AppError>
where
    S: RepositoryStore,
    T: TelegramGateway,
{
    let (repos, total, clamped_page) = store
        .list_user_repos(chat_id, page_limit, requested_page)
        .await?;
    let (text, markup) = build_repos_list_view(&repos, total, clamped_page, page_limit);
    telegram
        .edit_message_text(&EditMessageTextParams::new(
            chat_id, message_id, text, markup,
        ))
        .await
}

#[cfg_attr(
    not(any(target_arch = "wasm32", test)),
    expect(dead_code, reason = "used by wasm32 entrypoint and native tests")
)]
fn is_command(trimmed: &str, command: &str) -> bool {
    let first_token = trimmed.split_whitespace().next().unwrap_or("");
    let base = first_token.split('@').next().unwrap_or(first_token);
    base.eq_ignore_ascii_case(command)
}

/// Determines all new releases in a freshly polled GitHub repository snapshot.
///
/// Handles prerelease promotions and simultaneous stable + prerelease releases
/// while preventing false re-notifications when a prerelease is deleted and the
/// latest release rolls back to an already-seen stable release ID.
#[must_use]
pub fn detect_new_releases(prev: &StoredRepoState, curr: &GitHubRepoInfo) -> Vec<DetectedRelease> {
    let mut detected = Vec::with_capacity(2);
    let mut emitted_stable_id: Option<&str> = None;

    if let Some(stable) = curr.stable_release.as_ref()
        && !stable.id.is_empty()
        && stable.id != prev.stable_release_id
    {
        emitted_stable_id = Some(stable.id.as_str());
        detected.push(DetectedRelease {
            id: stable.id.clone(),
            tag_name: stable.tag_name.clone(),
            is_prerelease: false,
        });
    }

    if let Some(latest) = curr.latest_release.as_ref()
        && !latest.id.is_empty()
        && latest.id != prev.latest_release_id
        && latest.id != prev.stable_release_id
        && emitted_stable_id != Some(latest.id.as_str())
    {
        detected.push(DetectedRelease {
            id: latest.id.clone(),
            tag_name: latest.tag_name.clone(),
            is_prerelease: latest.is_prerelease,
        });
    }

    detected
}

/// Runs one leased, subrequest- and D1-budgeted polling + notification fan-out cycle.
#[cfg_attr(
    not(any(target_arch = "wasm32", test)),
    expect(dead_code, reason = "used by wasm32 entrypoint and native tests")
)]
pub(crate) async fn run_sync_cycle<S, G, T>(
    store: &S,
    github: &G,
    telegram: &T,
    config: SyncConfig,
    now_ts: i64,
    lease_owner: &str,
) -> Result<SyncReport, AppError>
where
    S: RepositoryStore,
    G: GitHubGateway,
    T: TelegramGateway,
{
    let acquired = store
        .acquire_sync_lease(now_ts, SYNC_LEASE_DURATION_SECS, lease_owner)
        .await?;
    if !acquired {
        return Ok(SyncReport::default());
    }

    let result = run_sync_cycle_inner(store, github, telegram, config, now_ts).await;
    let _ = store.release_sync_lease(lease_owner).await;
    result
}

#[cfg_attr(
    not(any(target_arch = "wasm32", test)),
    expect(dead_code, reason = "used by wasm32 entrypoint and native tests")
)]
async fn run_sync_cycle_inner<S, G, T>(
    store: &S,
    github: &G,
    telegram: &T,
    config: SyncConfig,
    now_ts: i64,
) -> Result<SyncReport, AppError>
where
    S: RepositoryStore,
    G: GitHubGateway,
    T: TelegramGateway,
{
    let mut report = SyncReport::default();
    let mut remaining_budget = MAX_SUBREQUEST_BUDGET;
    let mut d1_ops_remaining = MAX_D1_OPS_PER_RUN;

    let pending_jobs = store
        .fetch_pending_jobs(MAX_JOBS_FETCHED_PER_RUN, now_ts)
        .await?;
    d1_ops_remaining = d1_ops_remaining.saturating_sub(1);

    // Always allow at least 1 GraphQL batch so release discovery never starves behind
    // a large notification backlog, while keeping subrequests strictly within Free limits.
    let reserved_for_notifications = if pending_jobs.is_empty() {
        0
    } else {
        config
            .max_notifications_per_run
            .min(remaining_budget.saturating_sub(1))
    };
    let gql_budget = config
        .max_gql_batches_per_run
        .min(remaining_budget.saturating_sub(reserved_for_notifications));

    // Phase A: Poll stalest watched repositories in parameterized GraphQL batches.
    if gql_budget > 0 && config.gql_batch_size > 0 && d1_ops_remaining > 4 {
        let total_due_limit = gql_budget.saturating_mul(config.gql_batch_size);
        let due_repos = store
            .fetch_due_repos(total_due_limit, now_ts, config.min_poll_interval_secs)
            .await?;
        d1_ops_remaining = d1_ops_remaining.saturating_sub(1);

        let mut checked_ids: Vec<RepoDbId> = Vec::new();
        let mut deleted_repo_ids: Vec<RepoDbId> = Vec::new();
        let mut updated_repos: Vec<(RepoDbId, GitHubRepoInfo)> = Vec::new();
        let mut new_jobs: Vec<NewReleaseNotification> = Vec::new();

        for chunk in due_repos.chunks(config.gql_batch_size) {
            if remaining_budget == 0 {
                break;
            }
            let targets: Vec<RepoPollTarget> = chunk
                .iter()
                .map(|r| RepoPollTarget {
                    db_id: r.id,
                    owner: r.owner.clone(),
                    name: r.name.clone(),
                })
                .collect();

            remaining_budget = remaining_budget.saturating_sub(1);
            let outcomes = match github.fetch_repos_batch(&targets).await {
                Ok(outcomes) => outcomes,
                Err(err) => {
                    report.errors.push(err.to_string());
                    break;
                }
            };

            report.repos_checked = report.repos_checked.saturating_add(outcomes.len());

            for (prev, (db_id, outcome)) in chunk.iter().zip(outcomes) {
                match outcome {
                    RepoCheckOutcome::NotFound => {
                        deleted_repo_ids.push(db_id);
                    }
                    RepoCheckOutcome::TransientError(msg) => {
                        checked_ids.push(db_id);
                        report
                            .errors
                            .push(format!("{}/{}: {msg}", prev.owner, prev.name));
                    }
                    RepoCheckOutcome::Resolved(info) => {
                        let releases = detect_new_releases(prev, &info);
                        let cooldown_elapsed = prev.last_notified_at == 0
                            || now_ts.saturating_sub(prev.last_notified_at)
                                >= REPO_NOTIFY_COOLDOWN_SECS;

                        if !releases.is_empty() && cooldown_elapsed {
                            for rel in releases {
                                new_jobs.push(NewReleaseNotification {
                                    repo_id: db_id,
                                    repo_name: info.name.clone(),
                                    repo_url: info.url.clone(),
                                    release_id: rel.id,
                                    release_tag: rel.tag_name,
                                    is_prerelease: rel.is_prerelease,
                                });
                            }
                            updated_repos.push((db_id, info));
                        } else if repo_metadata_changed(prev, &info) {
                            updated_repos.push((db_id, info));
                        } else {
                            checked_ids.push(db_id);
                        }
                    }
                }
            }
        }

        if !deleted_repo_ids.is_empty() && d1_ops_remaining > 2 {
            let removed = store.purge_deleted_repos(&deleted_repo_ids).await?;
            d1_ops_remaining = d1_ops_remaining.saturating_sub(1);
            report.repos_removed = report.repos_removed.saturating_add(removed);
        }

        report.jobs_created = new_jobs.len();
        store
            .apply_repo_updates(&checked_ids, &updated_repos, &new_jobs, now_ts)
            .await?;
        d1_ops_remaining = d1_ops_remaining.saturating_sub(1);
    }

    // Phase B: Drain pending notification jobs fairly within remaining subrequest & D1 budgets.
    let jobs_to_drain = if report.jobs_created > 0
        && pending_jobs.len() < MAX_JOBS_FETCHED_PER_RUN
        && d1_ops_remaining > 2
    {
        d1_ops_remaining = d1_ops_remaining.saturating_sub(1);
        store
            .fetch_pending_jobs(MAX_JOBS_FETCHED_PER_RUN, now_ts)
            .await?
    } else {
        pending_jobs
    };

    let mut notif_budget = remaining_budget.min(config.max_notifications_per_run);
    'jobs: for job in jobs_to_drain {
        if notif_budget == 0 || d1_ops_remaining < 3 {
            break;
        }

        let ahead_set: BTreeSet<i64> = job.delivered_ahead.iter().copied().collect();
        let fetch_limit = notif_budget.saturating_add(ahead_set.len());
        let raw_subs = store
            .fetch_job_subscribers(
                job.repo_id,
                job.is_prerelease,
                job.cursor_chat_id,
                fetch_limit,
            )
            .await?;
        d1_ops_remaining = d1_ops_remaining.saturating_sub(1);

        let raw_is_final = raw_subs.len() < fetch_limit;
        let mut eligible: Vec<ChatId> = raw_subs
            .into_iter()
            .filter(|cid| !ahead_set.contains(&cid.0))
            .collect();
        let is_final_chunk = raw_is_final && eligible.len() <= notif_budget;
        eligible.truncate(notif_budget);

        if eligible.is_empty() {
            if raw_is_final {
                store.complete_job(job.id).await?;
                d1_ops_remaining = d1_ops_remaining.saturating_sub(1);
            }
            continue;
        }

        let mut safe_cursor: Option<i64> = None;
        let mut delivered_ahead: BTreeSet<i64> = ahead_set;
        let mut job_backoff: Option<(i64, u32)> = None;
        let mut hit_rate_limit = false;

        for wave in eligible.chunks(NOTIFICATION_WAVE_SIZE) {
            if notif_budget == 0 || d1_ops_remaining < 2 {
                break;
            }
            notif_budget = notif_budget.saturating_sub(wave.len());

            let repo_name = job.repo_name.as_str();
            let repo_url = job.repo_url.as_str();
            let release_tag = job.release_tag.as_str();
            let is_prerelease = job.is_prerelease;

            let mut results: Vec<(ChatId, Result<(), AppError>)> =
                stream::iter(wave.iter().copied().map(|chat_id| async move {
                    let msg = build_release_notification(
                        chat_id,
                        repo_name,
                        repo_url,
                        release_tag,
                        is_prerelease,
                    );
                    let res = telegram.send_message(&msg).await;
                    (chat_id, res)
                }))
                .buffer_unordered(NOTIFICATION_WAVE_SIZE)
                .collect()
                .await;

            results.sort_by_key(|(chat_id, _)| chat_id.0);

            let mut gone_chats: Vec<ChatId> = Vec::new();
            let mut wave_blocked = false;
            let mut wave_rate_limit_secs: Option<i64> = None;
            let mut wave_transient_err = false;

            for (chat_id, res) in results {
                match res {
                    Ok(()) => {
                        report.notifications_sent = report.notifications_sent.saturating_add(1);
                        if wave_blocked {
                            delivered_ahead.insert(chat_id.0);
                        } else {
                            safe_cursor = Some(chat_id.0);
                        }
                    }
                    Err(AppError::TelegramApi {
                        status,
                        description,
                        retry_after,
                    }) => {
                        if is_permanent_chat_gone(status, &description) {
                            gone_chats.push(chat_id);
                            if wave_blocked {
                                delivered_ahead.insert(chat_id.0);
                            } else {
                                safe_cursor = Some(chat_id.0);
                            }
                        } else if status == 429 || retry_after.is_some() {
                            wave_blocked = true;
                            hit_rate_limit = true;
                            let delay = retry_after
                                .and_then(|s| i64::try_from(s).ok())
                                .filter(|&s| s > 0)
                                .unwrap_or(DEFAULT_RETRY_AFTER_SECS);
                            wave_rate_limit_secs =
                                Some(wave_rate_limit_secs.map_or(delay, |prev| prev.max(delay)));
                            report.errors.push(format!(
                                "telegram 429 rate limit on job {}: {description}",
                                job.id
                            ));
                        } else {
                            report.errors.push(format!(
                                "telegram send failed ({status}) for chat {}: {description}",
                                chat_id.0
                            ));
                            if job.retry_count < MAX_TRANSIENT_JOB_RETRIES {
                                wave_blocked = true;
                                wave_transient_err = true;
                            } else if wave_blocked {
                                delivered_ahead.insert(chat_id.0);
                            } else {
                                safe_cursor = Some(chat_id.0);
                            }
                        }
                    }
                    Err(err) => {
                        report.errors.push(err.to_string());
                        if job.retry_count < MAX_TRANSIENT_JOB_RETRIES {
                            wave_blocked = true;
                            wave_transient_err = true;
                        } else if wave_blocked {
                            delivered_ahead.insert(chat_id.0);
                        } else {
                            safe_cursor = Some(chat_id.0);
                        }
                    }
                }
            }

            if !gone_chats.is_empty() && d1_ops_remaining > 1 {
                match store.purge_chats(&gone_chats).await {
                    Ok(purged) => {
                        report.chats_purged = report.chats_purged.saturating_add(purged);
                    }
                    Err(err) => report.errors.push(err.to_string()),
                }
                d1_ops_remaining = d1_ops_remaining.saturating_sub(1);
            }

            if let Some(delay) = wave_rate_limit_secs {
                job_backoff = Some((now_ts.saturating_add(delay), job.retry_count));
                break;
            }

            if wave_transient_err {
                job_backoff = Some((
                    now_ts.saturating_add(DEFAULT_RETRY_AFTER_SECS),
                    job.retry_count.saturating_add(1),
                ));
                break;
            }
        }

        if let Some(cursor) = safe_cursor {
            delivered_ahead.retain(|&id| id > cursor);
        }
        let ahead_vec: Vec<i64> = delivered_ahead.into_iter().collect();

        if let Some((next_attempt_at, retry_count)) = job_backoff {
            store
                .update_job_progress(
                    job.id,
                    safe_cursor,
                    next_attempt_at,
                    now_ts,
                    retry_count,
                    &ahead_vec,
                )
                .await?;
            d1_ops_remaining = d1_ops_remaining.saturating_sub(1);
            if hit_rate_limit {
                break 'jobs;
            }
            continue 'jobs;
        }

        if is_final_chunk && ahead_vec.is_empty() {
            store.complete_job(job.id).await?;
            d1_ops_remaining = d1_ops_remaining.saturating_sub(1);
        } else {
            store
                .update_job_progress(job.id, safe_cursor, 0, now_ts, 0, &ahead_vec)
                .await?;
            d1_ops_remaining = d1_ops_remaining.saturating_sub(1);
        }
    }

    Ok(report)
}

#[cfg_attr(
    not(any(target_arch = "wasm32", test)),
    expect(dead_code, reason = "used by wasm32 entrypoint and native tests")
)]
fn repo_metadata_changed(prev: &StoredRepoState, curr: &GitHubRepoInfo) -> bool {
    let curr_stable_id = curr.stable_release.as_ref().map_or("", |r| r.id.as_str());
    let curr_stable_tag = curr
        .stable_release
        .as_ref()
        .map_or("", |r| r.tag_name.as_str());
    let curr_latest_id = curr.latest_release.as_ref().map_or("", |r| r.id.as_str());
    let curr_latest_tag = curr
        .latest_release
        .as_ref()
        .map_or("", |r| r.tag_name.as_str());
    let curr_is_pre = curr
        .latest_release
        .as_ref()
        .is_some_and(|r| r.is_prerelease);

    prev.owner != curr.owner
        || prev.name != curr.name
        || prev.url != curr.url
        || prev.stable_release_id != curr_stable_id
        || prev.stable_release_tag != curr_stable_tag
        || prev.latest_release_id != curr_latest_id
        || prev.latest_release_tag != curr_latest_tag
        || prev.latest_is_prerelease != curr_is_pre
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    reason = "test assertions panic on unexpected failures"
)]
mod tests {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    use super::*;
    use crate::consts::MIN_CURSOR_CHAT_ID;
    use crate::db::{BotStats, NotificationJob, UserWatchedRepo};
    use crate::github::ReleaseSnapshot;
    use crate::telegram::{
        CallbackQuery, Chat, MaybeInaccessibleMessage, Message, SetWebhookParams, User, clamp_page,
    };

    // Pure-safe single-threaded executor using Rust 1.85+ `Waker::noop()`.
    fn block_on<F: Future>(future: F) -> F::Output {
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut pinned = pin!(future);
        match pinned.as_mut().poll(&mut cx) {
            Poll::Ready(val) => val,
            Poll::Pending => panic!("mock future unexpectedly returned Pending"),
        }
    }

    #[derive(Default)]
    struct MockStore {
        awaiting: RefCell<BTreeMap<i64, i64>>, // chat_id -> awaiting_user_id
        rate_limits: RefCell<BTreeMap<i64, (i64, u32)>>,
        next_repo_id: RefCell<i64>,
        next_job_id: RefCell<i64>,
        repos: RefCell<BTreeMap<i64, StoredRepoState>>,
        repo_checked_at: RefCell<BTreeMap<i64, i64>>,
        github_to_id: RefCell<BTreeMap<String, i64>>,
        subs: RefCell<BTreeMap<(i64, i64), bool>>,
        jobs: RefCell<BTreeMap<i64, NotificationJob>>,
        purged_chats: RefCell<Vec<i64>>,
        purged_repos: RefCell<Vec<i64>>,
        lease: RefCell<Option<(i64, String)>>,
    }

    impl MockStore {
        fn seed_repo_with_subscribers(
            &self,
            info: &GitHubRepoInfo,
            subscribers: &[(i64, bool)],
        ) -> RepoDbId {
            let id = {
                let mut next = self.next_repo_id.borrow_mut();
                *next += 1;
                *next
            };
            self.repos.borrow_mut().insert(
                id,
                StoredRepoState {
                    id: RepoDbId(id),
                    owner: info.owner.clone(),
                    name: info.name.clone(),
                    url: info.url.clone(),
                    stable_release_id: info
                        .stable_release
                        .as_ref()
                        .map_or_else(String::new, |r| r.id.clone()),
                    stable_release_tag: info
                        .stable_release
                        .as_ref()
                        .map_or_else(String::new, |r| r.tag_name.clone()),
                    latest_release_id: info
                        .latest_release
                        .as_ref()
                        .map_or_else(String::new, |r| r.id.clone()),
                    latest_release_tag: info
                        .latest_release
                        .as_ref()
                        .map_or_else(String::new, |r| r.tag_name.clone()),
                    latest_is_prerelease: info
                        .latest_release
                        .as_ref()
                        .is_some_and(|r| r.is_prerelease),
                    last_notified_at: 0,
                },
            );
            self.repo_checked_at.borrow_mut().insert(id, 0);
            self.github_to_id
                .borrow_mut()
                .insert(info.github_id.clone(), id);
            for (chat_id, pre) in subscribers {
                self.subs.borrow_mut().insert((*chat_id, id), *pre);
            }
            RepoDbId(id)
        }
    }

    impl RepositoryStore for MockStore {
        async fn is_awaiting_add(&self, chat_id: ChatId, user_id: i64) -> Result<bool, AppError> {
            let map = self.awaiting.borrow();
            Ok(if chat_id.0 < 0 {
                map.get(&chat_id.0).copied() == Some(user_id)
            } else {
                map.contains_key(&chat_id.0)
            })
        }

        async fn set_awaiting_add(
            &self,
            chat_id: ChatId,
            user_id: i64,
            awaiting: bool,
        ) -> Result<(), AppError> {
            let mut map = self.awaiting.borrow_mut();
            if awaiting {
                map.insert(chat_id.0, user_id);
            } else {
                map.remove(&chat_id.0);
            }
            Ok(())
        }

        async fn check_and_record_rate_limit(
            &self,
            chat_id: ChatId,
            now_ts: i64,
            window_secs: i64,
            max_actions: u32,
        ) -> Result<bool, AppError> {
            let mut map = self.rate_limits.borrow_mut();
            if let Some((start, count)) = map.get_mut(&chat_id.0)
                && now_ts.saturating_sub(*start) < window_secs
            {
                if *count >= max_actions {
                    return Ok(false);
                }
                *count += 1;
                return Ok(true);
            }
            map.insert(chat_id.0, (now_ts, 1));
            Ok(true)
        }

        async fn count_user_repos(&self, chat_id: ChatId) -> Result<usize, AppError> {
            Ok(self
                .subs
                .borrow()
                .keys()
                .filter(|(cid, _)| *cid == chat_id.0)
                .count())
        }

        async fn list_user_repos(
            &self,
            chat_id: ChatId,
            limit: usize,
            page: usize,
        ) -> Result<(Vec<UserWatchedRepo>, usize, usize), AppError> {
            let repos = self.repos.borrow();
            let mut list: Vec<UserWatchedRepo> = self
                .subs
                .borrow()
                .iter()
                .filter(|((cid, _), _)| *cid == chat_id.0)
                .filter_map(|((_, rid), pre)| {
                    repos.get(rid).map(|r| UserWatchedRepo {
                        repo_id: r.id,
                        name: r.name.clone(),
                        url: r.url.clone(),
                        stable_release_tag: r.stable_release_tag.clone(),
                        latest_release_tag: r.latest_release_tag.clone(),
                        notify_prerelease: *pre,
                    })
                })
                .collect();
            list.sort_by(|a, b| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
                    .then_with(|| a.repo_id.0.cmp(&b.repo_id.0))
            });
            let total = list.len();
            let clamped = clamp_page(page, total, limit);
            let start = clamped.saturating_mul(limit);
            let slice = list.into_iter().skip(start).take(limit).collect();
            Ok((slice, total, clamped))
        }

        async fn subscribe_repo(
            &self,
            chat_id: ChatId,
            repo: &GitHubRepoInfo,
            max_subs_per_chat: usize,
            max_total_repos: usize,
        ) -> Result<SubscribeOutcome, AppError> {
            if let Some(&rid) = self.github_to_id.borrow().get(&repo.github_id)
                && self.subs.borrow().contains_key(&(chat_id.0, rid))
            {
                return Ok(SubscribeOutcome::AlreadyExists);
            }
            if self.count_user_repos(chat_id).await? >= max_subs_per_chat {
                return Ok(SubscribeOutcome::ChatLimitReached);
            }
            let existing_id = self.github_to_id.borrow().get(&repo.github_id).copied();
            if existing_id.is_none() && self.repos.borrow().len() >= max_total_repos {
                return Ok(SubscribeOutcome::GlobalLimitReached);
            }
            let rid = match existing_id {
                Some(id) => id,
                None => self.seed_repo_with_subscribers(repo, &[]).0,
            };
            self.subs.borrow_mut().insert((chat_id.0, rid), false);
            Ok(SubscribeOutcome::Added)
        }

        async fn unsubscribe_repo(
            &self,
            chat_id: ChatId,
            repo_id: RepoDbId,
        ) -> Result<(), AppError> {
            self.subs.borrow_mut().remove(&(chat_id.0, repo_id.0));
            Ok(())
        }

        async fn set_notify_prerelease(
            &self,
            chat_id: ChatId,
            repo_id: RepoDbId,
            enable: bool,
        ) -> Result<(), AppError> {
            if let Some(val) = self.subs.borrow_mut().get_mut(&(chat_id.0, repo_id.0)) {
                *val = enable;
            }
            Ok(())
        }

        async fn purge_chats(&self, chat_ids: &[ChatId]) -> Result<usize, AppError> {
            for chat_id in chat_ids {
                self.subs
                    .borrow_mut()
                    .retain(|(cid, _), _| *cid != chat_id.0);
                self.awaiting.borrow_mut().remove(&chat_id.0);
                self.purged_chats.borrow_mut().push(chat_id.0);
            }
            Ok(chat_ids.len())
        }

        async fn purge_deleted_repos(&self, repo_ids: &[RepoDbId]) -> Result<usize, AppError> {
            for repo_id in repo_ids {
                self.repos.borrow_mut().remove(&repo_id.0);
                self.subs
                    .borrow_mut()
                    .retain(|(_, rid), _| *rid != repo_id.0);
                self.jobs.borrow_mut().retain(|_, j| j.repo_id != *repo_id);
                self.purged_repos.borrow_mut().push(repo_id.0);
            }
            Ok(repo_ids.len())
        }

        async fn acquire_sync_lease(
            &self,
            now_ts: i64,
            lease_secs: i64,
            owner_token: &str,
        ) -> Result<bool, AppError> {
            let mut lease = self.lease.borrow_mut();
            if let Some((until, _)) = lease.as_ref()
                && *until > now_ts
            {
                return Ok(false);
            }
            *lease = Some((now_ts.saturating_add(lease_secs), owner_token.to_owned()));
            Ok(true)
        }

        async fn release_sync_lease(&self, owner_token: &str) -> Result<(), AppError> {
            let mut lease = self.lease.borrow_mut();
            if let Some((_, owner)) = lease.as_ref()
                && owner == owner_token
            {
                *lease = None;
            }
            Ok(())
        }

        async fn fetch_due_repos(
            &self,
            limit: usize,
            now_ts: i64,
            min_poll_interval_secs: i64,
        ) -> Result<Vec<StoredRepoState>, AppError> {
            let stale_before = now_ts.saturating_sub(min_poll_interval_secs);
            let active_repo_ids: BTreeSet<i64> =
                self.subs.borrow().keys().map(|(_, rid)| *rid).collect();
            let checked = self.repo_checked_at.borrow();
            Ok(self
                .repos
                .borrow()
                .values()
                .filter(|r| {
                    active_repo_ids.contains(&r.id.0)
                        && checked.get(&r.id.0).copied().unwrap_or(0) <= stale_before
                })
                .take(limit)
                .cloned()
                .collect())
        }

        async fn apply_repo_updates(
            &self,
            checked_ids: &[RepoDbId],
            updated_repos: &[(RepoDbId, GitHubRepoInfo)],
            new_jobs: &[NewReleaseNotification],
            now_ts: i64,
        ) -> Result<(), AppError> {
            for rid in checked_ids {
                self.repo_checked_at.borrow_mut().insert(rid.0, now_ts);
            }
            for (rid, info) in updated_repos {
                self.repo_checked_at.borrow_mut().insert(rid.0, now_ts);
                if let Some(state) = self.repos.borrow_mut().get_mut(&rid.0) {
                    state.owner.clone_from(&info.owner);
                    state.name.clone_from(&info.name);
                    state.url.clone_from(&info.url);
                    state.stable_release_id = info
                        .stable_release
                        .as_ref()
                        .map_or_else(String::new, |r| r.id.clone());
                    state.stable_release_tag = info
                        .stable_release
                        .as_ref()
                        .map_or_else(String::new, |r| r.tag_name.clone());
                    state.latest_release_id = info
                        .latest_release
                        .as_ref()
                        .map_or_else(String::new, |r| r.id.clone());
                    state.latest_release_tag = info
                        .latest_release
                        .as_ref()
                        .map_or_else(String::new, |r| r.tag_name.clone());
                    state.latest_is_prerelease = info
                        .latest_release
                        .as_ref()
                        .is_some_and(|r| r.is_prerelease);
                }
            }
            for new_job in new_jobs {
                self.jobs.borrow_mut().retain(|_, j| {
                    !(j.repo_id == new_job.repo_id
                        && j.is_prerelease == new_job.is_prerelease
                        && j.release_id != new_job.release_id)
                });
                let dup =
                    self.jobs.borrow().values().any(|j| {
                        j.repo_id == new_job.repo_id && j.release_id == new_job.release_id
                    });
                if !dup {
                    let id = {
                        let mut next = self.next_job_id.borrow_mut();
                        *next += 1;
                        *next
                    };
                    self.jobs.borrow_mut().insert(
                        id,
                        NotificationJob {
                            id,
                            repo_id: new_job.repo_id,
                            repo_name: new_job.repo_name.clone(),
                            repo_url: new_job.repo_url.clone(),
                            release_id: new_job.release_id.clone(),
                            release_tag: new_job.release_tag.clone(),
                            is_prerelease: new_job.is_prerelease,
                            cursor_chat_id: MIN_CURSOR_CHAT_ID,
                            next_attempt_at: 0,
                            last_served_at: 0,
                            retry_count: 0,
                            delivered_ahead: Vec::new(),
                        },
                    );
                }
                if let Some(state) = self.repos.borrow_mut().get_mut(&new_job.repo_id.0) {
                    state.last_notified_at = now_ts;
                }
            }
            Ok(())
        }

        async fn fetch_pending_jobs(
            &self,
            limit: usize,
            now_ts: i64,
        ) -> Result<Vec<NotificationJob>, AppError> {
            let mut eligible: Vec<NotificationJob> = self
                .jobs
                .borrow()
                .values()
                .filter(|j| j.next_attempt_at <= now_ts)
                .cloned()
                .collect();
            eligible.sort_by_key(|j| (j.last_served_at, j.id));
            eligible.truncate(limit);
            Ok(eligible)
        }

        async fn fetch_job_subscribers(
            &self,
            repo_id: RepoDbId,
            is_prerelease: bool,
            after_chat_id: i64,
            limit: usize,
        ) -> Result<Vec<ChatId>, AppError> {
            Ok(self
                .subs
                .borrow()
                .iter()
                .filter(|((cid, rid), pre)| {
                    *rid == repo_id.0 && *cid > after_chat_id && (!is_prerelease || **pre)
                })
                .take(limit)
                .map(|((cid, _), _)| ChatId(*cid))
                .collect())
        }

        async fn update_job_progress(
            &self,
            job_id: i64,
            new_cursor: Option<i64>,
            next_attempt_at: i64,
            last_served_at: i64,
            retry_count: u32,
            delivered_ahead: &[i64],
        ) -> Result<(), AppError> {
            if let Some(job) = self.jobs.borrow_mut().get_mut(&job_id) {
                if let Some(c) = new_cursor {
                    job.cursor_chat_id = job.cursor_chat_id.max(c);
                }
                job.next_attempt_at = next_attempt_at;
                job.last_served_at = last_served_at;
                job.retry_count = retry_count;
                job.delivered_ahead = delivered_ahead.to_vec();
            }
            Ok(())
        }

        async fn complete_job(&self, job_id: i64) -> Result<(), AppError> {
            self.jobs.borrow_mut().remove(&job_id);
            Ok(())
        }

        async fn get_stats(&self) -> Result<BotStats, AppError> {
            let subs = self.subs.borrow();
            let unique_users = subs.keys().map(|(c, _)| *c).collect::<BTreeSet<_>>().len() as u64;
            let unique_repos = subs.keys().map(|(_, r)| *r).collect::<BTreeSet<_>>().len() as u64;
            Ok(BotStats {
                unique_users,
                unique_repos,
            })
        }
    }

    #[derive(Default)]
    struct MockGitHub {
        by_slug: RefCell<BTreeMap<(String, String), RepoCheckOutcome>>,
    }

    impl GitHubGateway for MockGitHub {
        async fn fetch_repo(&self, slug: &RepoSlug) -> Result<RepoCheckOutcome, AppError> {
            Ok(self
                .by_slug
                .borrow()
                .get(&(slug.owner.clone(), slug.name.clone()))
                .cloned()
                .unwrap_or(RepoCheckOutcome::NotFound))
        }

        async fn fetch_repos_batch(
            &self,
            targets: &[RepoPollTarget],
        ) -> Result<Vec<(RepoDbId, RepoCheckOutcome)>, AppError> {
            let map = self.by_slug.borrow();
            Ok(targets
                .iter()
                .map(|t| {
                    let outcome = map
                        .get(&(t.owner.clone(), t.name.clone()))
                        .cloned()
                        .unwrap_or(RepoCheckOutcome::NotFound);
                    (t.db_id, outcome)
                })
                .collect())
        }
    }

    #[derive(Default)]
    struct MockTelegram {
        sent: RefCell<Vec<SendMessageParams>>,
        edited: RefCell<Vec<EditMessageTextParams>>,
        answered: RefCell<Vec<String>>,
        blocked_chats: RefCell<BTreeSet<i64>>,
        rate_limit_once: RefCell<BTreeSet<i64>>,
        group_admins: RefCell<BTreeSet<(i64, i64)>>,
    }

    impl TelegramGateway for MockTelegram {
        async fn send_message(&self, params: &SendMessageParams) -> Result<(), AppError> {
            if self.blocked_chats.borrow().contains(&params.chat_id) {
                return Err(AppError::TelegramApi {
                    status: 403,
                    description: "Forbidden: bot was blocked by the user".to_owned(),
                    retry_after: None,
                });
            }
            if self.rate_limit_once.borrow_mut().remove(&params.chat_id) {
                return Err(AppError::TelegramApi {
                    status: 429,
                    description: "Too Many Requests: retry after 20".to_owned(),
                    retry_after: Some(20),
                });
            }
            self.sent.borrow_mut().push(params.clone());
            Ok(())
        }

        async fn edit_message_text(&self, params: &EditMessageTextParams) -> Result<(), AppError> {
            self.edited.borrow_mut().push(params.clone());
            Ok(())
        }

        async fn answer_callback_query(
            &self,
            params: &AnswerCallbackQueryParams,
        ) -> Result<(), AppError> {
            self.answered
                .borrow_mut()
                .push(params.callback_query_id.clone());
            Ok(())
        }

        async fn is_chat_admin(&self, chat_id: ChatId, user_id: i64) -> Result<bool, AppError> {
            Ok(self.group_admins.borrow().contains(&(chat_id.0, user_id)))
        }

        async fn set_webhook(&self, _params: &SetWebhookParams) -> Result<(), AppError> {
            Ok(())
        }
    }

    fn text_update_from(chat_id: i64, user_id: i64, text: &str) -> Update {
        Update {
            update_id: 1,
            message: Some(Message {
                message_id: 10,
                from: Some(User { id: user_id }),
                chat: Chat { id: chat_id },
                text: Some(text.to_owned()),
            }),
            callback_query: None,
        }
    }

    fn cb_update_from(chat_id: i64, user_id: i64, message_id: i64, data: &str) -> Update {
        Update {
            update_id: 2,
            message: None,
            callback_query: Some(CallbackQuery {
                id: "cb-1".to_owned(),
                from: Some(User { id: user_id }),
                message: Some(MaybeInaccessibleMessage {
                    message_id,
                    chat: Chat { id: chat_id },
                }),
                data: Some(data.to_owned()),
            }),
        }
    }

    fn default_bot_cfg(page_limit: usize) -> BotConfig {
        BotConfig {
            page_limit,
            max_subs_per_chat: 50,
            max_total_repos: 10_000,
        }
    }

    fn sample_repo(owner: &str, name: &str, rel: Option<(&str, &str, bool)>) -> GitHubRepoInfo {
        let latest_release = rel.map(|(id, tag, pre)| ReleaseSnapshot {
            id: id.to_owned(),
            tag_name: tag.to_owned(),
            is_prerelease: pre,
        });
        let stable_release = latest_release
            .as_ref()
            .filter(|r| !r.is_prerelease)
            .cloned();
        GitHubRepoInfo {
            github_id: format!("R_{owner}_{name}"),
            owner: owner.to_owned(),
            name: name.to_owned(),
            url: format!("https://github.com/{owner}/{name}"),
            stable_release,
            latest_release,
        }
    }

    #[test]
    fn full_conversation_flow_and_inplace_page_clamping() {
        block_on(async {
            let store = MockStore::default();
            let github = MockGitHub::default();
            let telegram = MockTelegram::default();
            let cid = 42_i64;
            let cfg = default_bot_cfg(1);

            let r1 = sample_repo("org", "alpha", Some(("REL1", "v1.0.0", false)));
            let r2 = sample_repo("org", "beta", None);
            github.by_slug.borrow_mut().insert(
                ("org".into(), "alpha".into()),
                RepoCheckOutcome::Resolved(r1),
            );
            github.by_slug.borrow_mut().insert(
                ("org".into(), "beta".into()),
                RepoCheckOutcome::Resolved(r2),
            );

            // /start and /about
            handle_telegram_update(
                &store,
                &github,
                &telegram,
                text_update_from(cid, cid, "/start"),
                cfg,
                100,
            )
            .await
            .unwrap();
            assert_eq!(telegram.sent.borrow().last().unwrap().text, START_MESSAGE);

            handle_telegram_update(
                &store,
                &github,
                &telegram,
                text_update_from(cid, cid, "/about@mybot"),
                cfg,
                101,
            )
            .await
            .unwrap();
            assert_eq!(telegram.sent.borrow().last().unwrap().text, ABOUT_MESSAGE);

            // Unknown text before entering Add mode
            handle_telegram_update(
                &store,
                &github,
                &telegram,
                text_update_from(cid, cid, "org/alpha"),
                cfg,
                102,
            )
            .await
            .unwrap();
            let sent_len = telegram.sent.borrow().len();
            assert_eq!(
                telegram.sent.borrow()[sent_len - 2].text,
                UNKNOWN_COMMAND_MESSAGE
            );
            assert_eq!(telegram.sent.borrow()[sent_len - 1].text, START_MESSAGE);

            // Enter Add mode -> invalid repo stays in add mode
            handle_telegram_update(
                &store,
                &github,
                &telegram,
                cb_update_from(cid, cid, 10, "2"),
                cfg,
                103,
            )
            .await
            .unwrap();
            assert!(store.is_awaiting_add(ChatId(cid), cid).await.unwrap());

            handle_telegram_update(
                &store,
                &github,
                &telegram,
                text_update_from(cid, cid, "bad input"),
                cfg,
                104,
            )
            .await
            .unwrap();
            assert_eq!(
                telegram.sent.borrow().last().unwrap().text,
                INVALID_REPO_MESSAGE
            );

            // Valid repo clears awaiting_add after handling
            handle_telegram_update(
                &store,
                &github,
                &telegram,
                text_update_from(cid, cid, "https://github.com/org/alpha"),
                cfg,
                105,
            )
            .await
            .unwrap();
            assert_eq!(
                telegram.sent.borrow().last().unwrap().text,
                ADDED_REPO_SUCCESSFULLY
            );
            assert!(!store.is_awaiting_add(ChatId(cid), cid).await.unwrap());

            // Re-enter add mode, duplicate add
            handle_telegram_update(
                &store,
                &github,
                &telegram,
                cb_update_from(cid, cid, 10, "2"),
                cfg,
                106,
            )
            .await
            .unwrap();
            handle_telegram_update(
                &store,
                &github,
                &telegram,
                text_update_from(cid, cid, "org/alpha"),
                cfg,
                107,
            )
            .await
            .unwrap();
            assert_eq!(
                telegram.sent.borrow().last().unwrap().text,
                REPO_EXISTS_MESSAGE
            );

            // Re-enter add mode, add repo without releases
            handle_telegram_update(
                &store,
                &github,
                &telegram,
                cb_update_from(cid, cid, 10, "2"),
                cfg,
                108,
            )
            .await
            .unwrap();
            handle_telegram_update(
                &store,
                &github,
                &telegram,
                text_update_from(cid, cid, "org/beta"),
                cfg,
                109,
            )
            .await
            .unwrap();
            assert_eq!(
                telegram.sent.borrow().last().unwrap().text,
                ADDED_REPO_NO_RELEASES
            );

            // Page limit = 1 -> open page 1 ("beta"), toggle Pre in-place (stays on page 1)
            handle_telegram_update(
                &store,
                &github,
                &telegram,
                cb_update_from(cid, cid, 10, "FWD_1"),
                cfg,
                110,
            )
            .await
            .unwrap();
            let beta_id = {
                let last = telegram.edited.borrow().last().unwrap().clone();
                let pre_btn = &last.reply_markup.unwrap().inline_keyboard[0][2];
                assert_eq!(pre_btn.text, "Pre: ❌");
                assert_eq!(pre_btn.callback_data.as_deref(), Some("FLOP_T_1_2"));
                2_i64
            };

            handle_telegram_update(
                &store,
                &github,
                &telegram,
                cb_update_from(cid, cid, 10, &format!("FLOP_T_1_{beta_id}")),
                cfg,
                111,
            )
            .await
            .unwrap();
            {
                let last = telegram.edited.borrow().last().unwrap().clone();
                let row = &last.reply_markup.unwrap().inline_keyboard[0];
                assert_eq!(row[0].text, "beta");
                assert_eq!(row[2].text, "Pre: ✔️");
            }

            // Delete "beta" from page 1 -> auto-clamps back to page 0 ("alpha")
            handle_telegram_update(
                &store,
                &github,
                &telegram,
                cb_update_from(cid, cid, 10, &format!("DEL_1_{beta_id}")),
                cfg,
                112,
            )
            .await
            .unwrap();
            {
                let last = telegram.edited.borrow().last().unwrap().clone();
                let row = &last.reply_markup.unwrap().inline_keyboard[0];
                assert_eq!(row[0].text, "alpha");
            }

            // Back to menu clears awaiting_add
            handle_telegram_update(
                &store,
                &github,
                &telegram,
                cb_update_from(cid, cid, 10, "101"),
                cfg,
                113,
            )
            .await
            .unwrap();
            assert!(!store.is_awaiting_add(ChatId(cid), cid).await.unwrap());
            assert_eq!(telegram.edited.borrow().last().unwrap().text, START_MESSAGE);
        });
    }

    #[test]
    fn group_chat_blocks_non_admins_and_scopes_awaiting_add_to_admin() {
        block_on(async {
            let store = MockStore::default();
            let github = MockGitHub::default();
            let telegram = MockTelegram::default();
            let group_id = -1001_i64;
            let admin_id = 10_i64;
            let member_id = 20_i64;
            let cfg = default_bot_cfg(5);

            telegram
                .group_admins
                .borrow_mut()
                .insert((group_id, admin_id));
            github.by_slug.borrow_mut().insert(
                ("org".into(), "repo".into()),
                RepoCheckOutcome::Resolved(sample_repo("org", "repo", None)),
            );

            // Non-admin cannot /start or add repos
            handle_telegram_update(
                &store,
                &github,
                &telegram,
                text_update_from(group_id, member_id, "/start"),
                cfg,
                100,
            )
            .await
            .unwrap();
            assert_eq!(
                telegram.sent.borrow().last().unwrap().text,
                GROUP_ADMIN_ONLY_MESSAGE
            );

            // Admin enters add mode; member's message is silently ignored
            handle_telegram_update(
                &store,
                &github,
                &telegram,
                cb_update_from(group_id, admin_id, 5, "2"),
                cfg,
                101,
            )
            .await
            .unwrap();
            let sent_before = telegram.sent.borrow().len();
            handle_telegram_update(
                &store,
                &github,
                &telegram,
                text_update_from(group_id, member_id, "org/repo"),
                cfg,
                102,
            )
            .await
            .unwrap();
            assert_eq!(telegram.sent.borrow().len(), sent_before);
            assert!(
                store
                    .is_awaiting_add(ChatId(group_id), admin_id)
                    .await
                    .unwrap()
            );

            // Admin successfully adds repo
            handle_telegram_update(
                &store,
                &github,
                &telegram,
                text_update_from(group_id, admin_id, "org/repo"),
                cfg,
                103,
            )
            .await
            .unwrap();
            assert_eq!(
                telegram.sent.borrow().last().unwrap().text,
                ADDED_REPO_NO_RELEASES
            );

            // Member cannot delete repo
            handle_telegram_update(
                &store,
                &github,
                &telegram,
                cb_update_from(group_id, member_id, 5, "DEL_0_1"),
                cfg,
                104,
            )
            .await
            .unwrap();
            assert_eq!(
                telegram.sent.borrow().last().unwrap().text,
                GROUP_ADMIN_ONLY_MESSAGE
            );
            assert_eq!(store.count_user_repos(ChatId(group_id)).await.unwrap(), 1);
        });
    }

    #[test]
    fn enforces_per_chat_cap_and_rate_limit() {
        block_on(async {
            let store = MockStore::default();
            let github = MockGitHub::default();
            let telegram = MockTelegram::default();
            let cid = 99_i64;
            let cfg = BotConfig {
                page_limit: 5,
                max_subs_per_chat: 1,
                max_total_repos: 10,
            };

            github.by_slug.borrow_mut().insert(
                ("org".into(), "r1".into()),
                RepoCheckOutcome::Resolved(sample_repo("org", "r1", None)),
            );
            github.by_slug.borrow_mut().insert(
                ("org".into(), "r2".into()),
                RepoCheckOutcome::Resolved(sample_repo("org", "r2", None)),
            );

            store
                .set_awaiting_add(ChatId(cid), cid, true)
                .await
                .unwrap();
            handle_telegram_update(
                &store,
                &github,
                &telegram,
                text_update_from(cid, cid, "org/r1"),
                cfg,
                100,
            )
            .await
            .unwrap();
            assert_eq!(store.count_user_repos(ChatId(cid)).await.unwrap(), 1);

            store
                .set_awaiting_add(ChatId(cid), cid, true)
                .await
                .unwrap();
            handle_telegram_update(
                &store,
                &github,
                &telegram,
                text_update_from(cid, cid, "org/r2"),
                cfg,
                101,
            )
            .await
            .unwrap();
            assert_eq!(
                telegram.sent.borrow().last().unwrap().text,
                REPO_LIMIT_REACHED_MESSAGE
            );
            assert_eq!(store.count_user_repos(ChatId(cid)).await.unwrap(), 1);

            // Exhaust rate limit window
            for i in 0..USER_RATE_LIMIT_MAX_ACTIONS {
                handle_telegram_update(
                    &store,
                    &github,
                    &telegram,
                    text_update_from(cid, cid, "/start"),
                    cfg,
                    102 + i64::from(i),
                )
                .await
                .unwrap();
            }
            assert_eq!(
                telegram.sent.borrow().last().unwrap().text,
                RATE_LIMITED_MESSAGE
            );
        });
    }

    #[test]
    fn cursor_fanout_drains_120_subscribers_with_no_duplicates_and_purges_blocked() {
        block_on(async {
            let store = MockStore::default();
            let github = MockGitHub::default();
            let telegram = MockTelegram::default();

            let initial = sample_repo("rust-lang", "rust", Some(("REL_1", "1.100.0", false)));
            let deleted = sample_repo("ghost", "gone", Some(("REL_X", "v0.1.0", false)));

            let subscribers: Vec<(i64, bool)> = (1..=120).map(|id| (id, id % 2 == 0)).collect();
            store.seed_repo_with_subscribers(&initial, &subscribers);
            store.seed_repo_with_subscribers(&deleted, &[(1, false)]);

            // Mark chat #10 as permanently blocked
            telegram.blocked_chats.borrow_mut().insert(10);

            // Publish new stable release for rust-lang/rust; omit ghost/gone -> NotFound
            let updated = sample_repo("rust-lang", "rust", Some(("REL_2", "1.101.0", false)));
            github.by_slug.borrow_mut().insert(
                ("rust-lang".into(), "rust".into()),
                RepoCheckOutcome::Resolved(updated),
            );

            let cfg = SyncConfig {
                gql_batch_size: 50,
                max_gql_batches_per_run: 2,
                max_notifications_per_run: 35,
                min_poll_interval_secs: 900,
            };

            let mut delivered_ids = Vec::new();
            for tick in 0..5 {
                let report = run_sync_cycle(
                    &store,
                    &github,
                    &telegram,
                    cfg,
                    1000 + tick * 60,
                    &format!("lease-{tick}"),
                )
                .await
                .unwrap();
                if tick == 0 {
                    assert_eq!(report.repos_removed, 1);
                    assert_eq!(report.jobs_created, 1);
                    assert_eq!(report.chats_purged, 1);
                }
            }

            for msg in telegram.sent.borrow().iter() {
                assert_eq!(msg.text, "New release: rust : 1.101.0");
                delivered_ids.push(msg.chat_id);
            }

            // 119 delivered + 1 blocked purged = 120 total, zero duplicates
            let unique: BTreeSet<i64> = delivered_ids.iter().copied().collect();
            assert_eq!(delivered_ids.len(), 119);
            assert_eq!(unique.len(), 119);
            assert!(!unique.contains(&10));
            assert_eq!(store.purged_chats.borrow().as_slice(), &[10]);
            assert_eq!(store.purged_repos.borrow().as_slice(), &[2]);
            assert!(store.jobs.borrow().is_empty());
        });
    }

    #[test]
    fn rate_limit_mid_wave_avoids_duplicate_notifications_via_delivered_ahead() {
        block_on(async {
            let store = MockStore::default();
            let github = MockGitHub::default();
            let telegram = MockTelegram::default();

            let initial = sample_repo("org", "app", Some(("R1", "v1.0.0", false)));
            let subs: Vec<(i64, bool)> = (1..=10).map(|id| (id, false)).collect();
            store.seed_repo_with_subscribers(&initial, &subs);

            github.by_slug.borrow_mut().insert(
                ("org".into(), "app".into()),
                RepoCheckOutcome::Resolved(sample_repo(
                    "org",
                    "app",
                    Some(("R2", "v2.0.0", false)),
                )),
            );
            // Trigger 429 on chat 2 (inside first wave [1..=5])
            telegram.rate_limit_once.borrow_mut().insert(2);

            let cfg = SyncConfig {
                gql_batch_size: 50,
                max_gql_batches_per_run: 1,
                max_notifications_per_run: 35,
                min_poll_interval_secs: 900,
            };

            // Tick 0 hits 429 on chat 2; chats 1,3,4,5 succeeded in the wave.
            run_sync_cycle(&store, &github, &telegram, cfg, 1000, "run-0")
                .await
                .unwrap();
            assert_eq!(store.jobs.borrow().len(), 1);
            let job = store.jobs.borrow().values().next().unwrap().clone();
            assert_eq!(job.cursor_chat_id, 1);
            assert_eq!(job.delivered_ahead, vec![3, 4, 5]);
            assert_eq!(job.next_attempt_at, 1020);

            // Tick 1 before backoff expires -> sends nothing
            let sent_after_0 = telegram.sent.borrow().len();
            run_sync_cycle(&store, &github, &telegram, cfg, 1010, "run-1")
                .await
                .unwrap();
            assert_eq!(telegram.sent.borrow().len(), sent_after_0);

            // Tick 2 after backoff expires -> delivers 2 and 6..=10, zero duplicates
            run_sync_cycle(&store, &github, &telegram, cfg, 1025, "run-2")
                .await
                .unwrap();
            assert!(store.jobs.borrow().is_empty());

            let delivered: Vec<i64> = telegram.sent.borrow().iter().map(|m| m.chat_id).collect();
            let unique: BTreeSet<i64> = delivered.iter().copied().collect();
            assert_eq!(delivered.len(), 10);
            assert_eq!(unique.len(), 10);
        });
    }

    #[test]
    fn sync_lease_blocks_overlapping_runs() {
        block_on(async {
            let store = MockStore::default();
            let github = MockGitHub::default();
            let telegram = MockTelegram::default();

            let r = sample_repo("org", "app", Some(("R1", "v1.0.0", false)));
            store.seed_repo_with_subscribers(&r, &[(1, false)]);
            github.by_slug.borrow_mut().insert(
                ("org".into(), "app".into()),
                RepoCheckOutcome::Resolved(sample_repo(
                    "org",
                    "app",
                    Some(("R2", "v2.0.0", false)),
                )),
            );

            assert!(
                store
                    .acquire_sync_lease(1000, 55, "holder-a")
                    .await
                    .unwrap()
            );
            let cfg = SyncConfig {
                gql_batch_size: 50,
                max_gql_batches_per_run: 1,
                max_notifications_per_run: 35,
                min_poll_interval_secs: 900,
            };
            let report = run_sync_cycle(&store, &github, &telegram, cfg, 1010, "holder-b")
                .await
                .unwrap();
            assert_eq!(report.repos_checked, 0);
            assert_eq!(report.notifications_sent, 0);
        });
    }

    #[test]
    fn detects_prerelease_promotion_simultaneous_releases_and_ignores_rollback() {
        let prev = StoredRepoState {
            id: RepoDbId(1),
            owner: "org".into(),
            name: "app".into(),
            url: "https://github.com/org/app".into(),
            stable_release_id: "STABLE_1".into(),
            stable_release_tag: "v1.0.0".into(),
            latest_release_id: "PRE_2".into(),
            latest_release_tag: "v1.1.0-rc1".into(),
            latest_is_prerelease: true,
            last_notified_at: 0,
        };

        // Prerelease deleted -> latest rolls back to STABLE_1 -> no notification
        let rolled_back = sample_repo("org", "app", Some(("STABLE_1", "v1.0.0", false)));
        assert!(detect_new_releases(&prev, &rolled_back).is_empty());

        // PRE_2 promoted to stable -> MUST notify stable release!
        let promoted = GitHubRepoInfo {
            github_id: "R".into(),
            owner: "org".into(),
            name: "app".into(),
            url: "https://github.com/org/app".into(),
            stable_release: Some(ReleaseSnapshot {
                id: "PRE_2".into(),
                tag_name: "v1.1.0".into(),
                is_prerelease: false,
            }),
            latest_release: Some(ReleaseSnapshot {
                id: "PRE_2".into(),
                tag_name: "v1.1.0".into(),
                is_prerelease: false,
            }),
        };
        assert_eq!(
            detect_new_releases(&prev, &promoted),
            vec![DetectedRelease {
                id: "PRE_2".into(),
                tag_name: "v1.1.0".into(),
                is_prerelease: false,
            }]
        );

        // Simultaneous new stable + newer prerelease -> emits BOTH
        let both = GitHubRepoInfo {
            github_id: "R".into(),
            owner: "org".into(),
            name: "app".into(),
            url: "https://github.com/org/app".into(),
            stable_release: Some(ReleaseSnapshot {
                id: "STABLE_2".into(),
                tag_name: "v1.1.0".into(),
                is_prerelease: false,
            }),
            latest_release: Some(ReleaseSnapshot {
                id: "PRE_3".into(),
                tag_name: "v1.2.0-alpha".into(),
                is_prerelease: true,
            }),
        };
        assert_eq!(detect_new_releases(&prev, &both).len(), 2);
    }

    #[test]
    fn fair_drain_services_multiple_small_jobs_in_one_tick() {
        block_on(async {
            let store = MockStore::default();
            let github = MockGitHub::default();
            let telegram = MockTelegram::default();

            for i in 1..=8_i64 {
                let name = format!("repo{i}");
                let r = sample_repo("org", &name, Some(("R1", "v1.0.0", false)));
                store.seed_repo_with_subscribers(&r, &[(100 + i, false)]);
                github.by_slug.borrow_mut().insert(
                    ("org".into(), name.clone()),
                    RepoCheckOutcome::Resolved(sample_repo(
                        "org",
                        &name,
                        Some(("R2", "v2.0.0", false)),
                    )),
                );
            }

            let cfg = SyncConfig {
                gql_batch_size: 50,
                max_gql_batches_per_run: 1,
                max_notifications_per_run: 35,
                min_poll_interval_secs: 900,
            };

            let report = run_sync_cycle(&store, &github, &telegram, cfg, 2000, "fair-1")
                .await
                .unwrap();
            assert_eq!(report.jobs_created, 8);
            assert_eq!(report.notifications_sent, 8);
            assert!(store.jobs.borrow().is_empty());
        });
    }
}
