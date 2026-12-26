//! Repository storage models, trait interface, and Cloudflare D1 implementation.

use crate::domain::{ChatId, RepoDbId};
use crate::error::AppError;
use crate::github::GitHubRepoInfo;

/// Repository joined with a user's subscription preference for list rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserWatchedRepo {
    /// Internal D1 surrogate ID for the repository.
    pub repo_id: RepoDbId,
    /// Repository name.
    pub name: String,
    /// Repository HTML URL.
    pub url: String,
    /// Latest stable release tag (empty if none).
    pub stable_release_tag: String,
    /// Latest published release tag (stable or prerelease; empty if none).
    pub latest_release_tag: String,
    /// Whether this user opted into prerelease notifications.
    pub notify_prerelease: bool,
}

/// Stored repository state loaded for round-robin polling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRepoState {
    /// Internal D1 surrogate ID.
    pub id: RepoDbId,
    /// Repository owner login.
    pub owner: String,
    /// Repository name.
    pub name: String,
    /// Repository HTML URL.
    pub url: String,
    /// Last seen stable release node ID.
    pub stable_release_id: String,
    /// Last seen stable release tag.
    pub stable_release_tag: String,
    /// Last seen latest (stable or prerelease) release node ID.
    pub latest_release_id: String,
    /// Last seen latest release tag.
    pub latest_release_tag: String,
    /// Whether the last seen latest release was a prerelease.
    pub latest_is_prerelease: bool,
    /// Unix timestamp of the last notification enqueued for this repository.
    pub last_notified_at: i64,
}

/// Result of attempting to subscribe a chat to a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubscribeOutcome {
    /// New subscription was inserted.
    Added,
    /// Chat already subscribed to this repository.
    AlreadyExists,
    /// Chat has reached its maximum subscription limit.
    ChatLimitReached,
    /// Global repository capacity has been reached.
    GlobalLimitReached,
    /// Repository was concurrently deleted while subscribing.
    RepoDeleted,
}

/// Queued cursor-based broadcast job for a newly detected release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationJob {
    /// Job row ID.
    pub id: i64,
    /// Target repository surrogate ID.
    pub repo_id: RepoDbId,
    /// Repository name snapshot.
    pub repo_name: String,
    /// Repository HTML URL snapshot.
    pub repo_url: String,
    /// Stable GitHub node ID (or legacy surrogate key) for deduplication.
    pub release_id: String,
    /// Release tag to announce.
    pub release_tag: String,
    /// Whether this notification is for a prerelease.
    pub is_prerelease: bool,
    /// Last delivered `chat_id` cursor (strictly increasing seek).
    pub cursor_chat_id: i64,
    /// Earliest Unix timestamp when this job may be retried.
    pub next_attempt_at: i64,
    /// Last Unix timestamp when this job was serviced (used for fair round-robin).
    pub last_served_at: i64,
    /// Consecutive transient error retry count.
    pub retry_count: u32,
    /// Chat IDs strictly above `cursor_chat_id` already delivered during a rate-limited wave.
    pub delivered_ahead: Vec<i64>,
}

/// New release notification job payload to insert when polling detects a release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewReleaseNotification {
    /// Target repository surrogate ID.
    pub repo_id: RepoDbId,
    /// Repository name.
    pub repo_name: String,
    /// Repository HTML URL.
    pub repo_url: String,
    /// GitHub release node ID for deduplication.
    pub release_id: String,
    /// New release tag.
    pub release_tag: String,
    /// Whether the new release is a prerelease.
    pub is_prerelease: bool,
}

/// Aggregate bot usage counts returned by `/stats`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BotStats {
    /// Number of distinct users watching at least one repository.
    pub unique_users: u64,
    /// Number of distinct repositories with at least one subscriber.
    pub unique_repos: u64,
}

/// Abstract persistence layer for testability and D1 execution.
///
/// Intentionally omits `+ Send` bounds because Cloudflare Workers Wasm futures are `!Send`.
#[cfg_attr(
    not(any(target_arch = "wasm32", test)),
    expect(dead_code, reason = "used by wasm32 entrypoint and native tests")
)]
pub(crate) trait RepositoryStore {
    async fn is_awaiting_add(&self, chat_id: ChatId, user_id: i64) -> Result<bool, AppError>;
    async fn set_awaiting_add(
        &self,
        chat_id: ChatId,
        user_id: i64,
        awaiting: bool,
    ) -> Result<(), AppError>;
    async fn check_and_record_rate_limit(
        &self,
        chat_id: ChatId,
        now_ts: i64,
        window_secs: i64,
        max_actions: u32,
    ) -> Result<bool, AppError>;
    async fn count_user_repos(&self, chat_id: ChatId) -> Result<usize, AppError>;
    /// Returns `(repos_on_page, total_count, clamped_page)`.
    async fn list_user_repos(
        &self,
        chat_id: ChatId,
        limit: usize,
        page: usize,
    ) -> Result<(Vec<UserWatchedRepo>, usize, usize), AppError>;
    async fn subscribe_repo(
        &self,
        chat_id: ChatId,
        repo: &GitHubRepoInfo,
        max_subs_per_chat: usize,
        max_total_repos: usize,
    ) -> Result<SubscribeOutcome, AppError>;
    async fn unsubscribe_repo(&self, chat_id: ChatId, repo_id: RepoDbId) -> Result<(), AppError>;
    async fn set_notify_prerelease(
        &self,
        chat_id: ChatId,
        repo_id: RepoDbId,
        enable: bool,
    ) -> Result<(), AppError>;
    async fn purge_chats(&self, chat_ids: &[ChatId]) -> Result<usize, AppError>;
    async fn purge_deleted_repos(&self, repo_ids: &[RepoDbId]) -> Result<usize, AppError>;
    async fn acquire_sync_lease(
        &self,
        now_ts: i64,
        lease_secs: i64,
        owner_token: &str,
    ) -> Result<bool, AppError>;
    async fn release_sync_lease(&self, owner_token: &str) -> Result<(), AppError>;
    async fn fetch_due_repos(
        &self,
        limit: usize,
        now_ts: i64,
        min_poll_interval_secs: i64,
    ) -> Result<Vec<StoredRepoState>, AppError>;
    async fn apply_repo_updates(
        &self,
        checked_ids: &[RepoDbId],
        updated_repos: &[(RepoDbId, GitHubRepoInfo)],
        new_jobs: &[NewReleaseNotification],
        now_ts: i64,
    ) -> Result<(), AppError>;
    async fn fetch_pending_jobs(
        &self,
        limit: usize,
        now_ts: i64,
    ) -> Result<Vec<NotificationJob>, AppError>;
    async fn fetch_job_subscribers(
        &self,
        repo_id: RepoDbId,
        is_prerelease: bool,
        after_chat_id: i64,
        limit: usize,
    ) -> Result<Vec<ChatId>, AppError>;
    async fn update_job_progress(
        &self,
        job_id: i64,
        new_cursor: Option<i64>,
        next_attempt_at: i64,
        last_served_at: i64,
        retry_count: u32,
        delivered_ahead: &[i64],
    ) -> Result<(), AppError>;
    async fn complete_job(&self, job_id: i64) -> Result<(), AppError>;
    #[cfg_attr(
        not(target_arch = "wasm32"),
        expect(dead_code, reason = "used by wasm32 /stats endpoint")
    )]
    async fn get_stats(&self) -> Result<BotStats, AppError>;
}

#[cfg(target_arch = "wasm32")]
mod d1_impl {
    use serde::Deserialize;
    use worker::D1Database;
    use worker::wasm_bindgen::JsValue;

    use super::*;
    use crate::consts::{
        JOB_TTL_SECS, MAX_PENDING_JOBS, MAX_PURGE_REPOS_PER_RUN, MIN_CURSOR_CHAT_ID,
        USER_PRUNE_AGE_SECS,
    };
    use crate::domain::{
        RepoSlug, encode_delivered_ahead, is_valid_github_repo_url, parse_delivered_ahead,
    };
    use crate::telegram::clamp_page;

    /// Cloudflare D1-backed [`RepositoryStore`].
    pub struct D1Store<'a> {
        db: &'a D1Database,
    }

    impl<'a> D1Store<'a> {
        /// Wraps a Cloudflare D1 binding handle.
        #[must_use]
        pub fn new(db: &'a D1Database) -> Self {
            Self { db }
        }
    }

    // D1 binds JS Numbers (not BigInts) for SQLite INTEGER parameters.
    // All Telegram chat_ids, timestamps, counts, and MIN_CURSOR_CHAT_ID (-9e15) fit
    // exactly in IEEE-754 f64 (safe range ±9_007_199_254_740_991).
    #[inline]
    fn js_int(value: i64) -> JsValue {
        JsValue::from_f64(value as f64)
    }

    #[inline]
    fn js_usize(value: usize) -> JsValue {
        JsValue::from_f64(value as f64)
    }

    #[inline]
    fn js_str(value: &str) -> JsValue {
        JsValue::from_str(value)
    }

    fn validate_repo_for_storage(repo: &GitHubRepoInfo) -> Result<(), AppError> {
        if !RepoSlug::is_valid_parts(&repo.owner, &repo.name) {
            return Err(AppError::Database(
                "refusing to persist invalid repository slug".to_owned(),
            ));
        }
        if !is_valid_github_repo_url(&repo.url) {
            return Err(AppError::Database(
                "refusing to persist invalid repository url".to_owned(),
            ));
        }
        Ok(())
    }

    fn result_changes(result: &worker::D1Result) -> usize {
        result
            .meta()
            .ok()
            .flatten()
            .and_then(|meta| meta.changes)
            .unwrap_or(0)
    }

    #[derive(Deserialize)]
    struct AwaitingRow {
        awaiting_add: i64,
        awaiting_user_id: i64,
    }

    #[derive(Deserialize)]
    struct RateLimitRow {
        rl_window_start: i64,
        rl_count: i64,
    }

    #[derive(Deserialize)]
    struct CountRow {
        cnt: i64,
    }

    #[derive(Deserialize)]
    struct IdRow {
        id: i64,
    }

    #[derive(Deserialize)]
    struct ExistsRow {
        present: i64,
    }

    #[derive(Deserialize)]
    struct WatchedRepoRow {
        repo_id: i64,
        name: String,
        url: String,
        stable_release_tag: String,
        latest_release_tag: String,
        notify_prerelease: i64,
    }

    #[derive(Deserialize)]
    struct StoredRepoRow {
        id: i64,
        owner: String,
        name: String,
        url: String,
        stable_release_id: String,
        stable_release_tag: String,
        latest_release_id: String,
        latest_release_tag: String,
        latest_is_prerelease: i64,
        last_notified_at: i64,
    }

    #[derive(Deserialize)]
    struct JobRow {
        id: i64,
        repo_id: i64,
        repo_name: String,
        repo_url: String,
        release_id: String,
        release_tag: String,
        is_prerelease: i64,
        cursor_chat_id: i64,
        next_attempt_at: i64,
        last_served_at: i64,
        retry_count: i64,
        delivered_ahead: String,
    }

    #[derive(Deserialize)]
    struct ChatIdRow {
        chat_id: i64,
    }

    impl RepositoryStore for D1Store<'_> {
        async fn is_awaiting_add(&self, chat_id: ChatId, user_id: i64) -> Result<bool, AppError> {
            let row = self
                .db
                .prepare("SELECT awaiting_add, awaiting_user_id FROM users WHERE chat_id = ?1")
                .bind(&[js_int(chat_id.0)])?
                .first::<AwaitingRow>(None)
                .await?;
            Ok(if chat_id.0 < 0 {
                row.is_some_and(|r| r.awaiting_add != 0 && r.awaiting_user_id == user_id)
            } else {
                row.is_some_and(|r| r.awaiting_add != 0)
            })
        }

        async fn set_awaiting_add(
            &self,
            chat_id: ChatId,
            user_id: i64,
            awaiting: bool,
        ) -> Result<(), AppError> {
            if !awaiting {
                self.db
                    .prepare(
                        "UPDATE users SET awaiting_add = 0, awaiting_user_id = 0 \
                         WHERE chat_id = ?1 AND awaiting_add != 0",
                    )
                    .bind(&[js_int(chat_id.0)])?
                    .run()
                    .await?;
                return Ok(());
            }

            self.db
                .prepare(
                    "INSERT INTO users (chat_id, awaiting_add, awaiting_user_id) \
                     VALUES (?1, 1, ?2) \
                     ON CONFLICT(chat_id) DO UPDATE SET \
                       awaiting_add = 1, \
                       awaiting_user_id = excluded.awaiting_user_id \
                     WHERE awaiting_add != 1 OR awaiting_user_id != excluded.awaiting_user_id",
                )
                .bind(&[js_int(chat_id.0), js_int(user_id)])?
                .run()
                .await?;
            Ok(())
        }

        async fn check_and_record_rate_limit(
            &self,
            chat_id: ChatId,
            now_ts: i64,
            window_secs: i64,
            max_actions: u32,
        ) -> Result<bool, AppError> {
            let row = self
                .db
                .prepare("SELECT rl_window_start, rl_count FROM users WHERE chat_id = ?1")
                .bind(&[js_int(chat_id.0)])?
                .first::<RateLimitRow>(None)
                .await?;

            if let Some(existing) = row
                && now_ts.saturating_sub(existing.rl_window_start) < window_secs
            {
                if existing.rl_count >= i64::from(max_actions) {
                    return Ok(false);
                }
                self.db
                    .prepare("UPDATE users SET rl_count = rl_count + 1 WHERE chat_id = ?1")
                    .bind(&[js_int(chat_id.0)])?
                    .run()
                    .await?;
                return Ok(true);
            }

            self.db
                .prepare(
                    "INSERT INTO users \
                     (chat_id, awaiting_add, awaiting_user_id, rl_window_start, rl_count) \
                     VALUES (?1, 0, 0, ?2, 1) \
                     ON CONFLICT(chat_id) DO UPDATE SET \
                       rl_window_start = excluded.rl_window_start, \
                       rl_count = 1",
                )
                .bind(&[js_int(chat_id.0), js_int(now_ts)])?
                .run()
                .await?;
            Ok(true)
        }

        async fn count_user_repos(&self, chat_id: ChatId) -> Result<usize, AppError> {
            let row = self
                .db
                .prepare("SELECT COUNT(*) AS cnt FROM subscriptions WHERE chat_id = ?1")
                .bind(&[js_int(chat_id.0)])?
                .first::<CountRow>(None)
                .await?;
            Ok(row.map_or(0, |r| r.cnt.max(0) as usize))
        }

        async fn list_user_repos(
            &self,
            chat_id: ChatId,
            limit: usize,
            page: usize,
        ) -> Result<(Vec<UserWatchedRepo>, usize, usize), AppError> {
            let total = self.count_user_repos(chat_id).await?;
            if total == 0 {
                return Ok((Vec::new(), 0, 0));
            }

            let clamped = clamp_page(page, total, limit);
            let offset = clamped.saturating_mul(limit);

            let rows = self
                .db
                .prepare(
                    "SELECT r.id AS repo_id, r.name, r.url, r.stable_release_tag, \
                            r.latest_release_tag, s.notify_prerelease \
                     FROM subscriptions s \
                     INNER JOIN repos r ON r.id = s.repo_id \
                     WHERE s.chat_id = ?1 \
                     ORDER BY r.name COLLATE NOCASE ASC, r.id ASC \
                     LIMIT ?2 OFFSET ?3",
                )
                .bind(&[js_int(chat_id.0), js_usize(limit), js_usize(offset)])?
                .all()
                .await?
                .results::<WatchedRepoRow>()?;

            let repos = rows
                .into_iter()
                .map(|r| UserWatchedRepo {
                    repo_id: RepoDbId(r.repo_id),
                    name: r.name,
                    url: r.url,
                    stable_release_tag: r.stable_release_tag,
                    latest_release_tag: r.latest_release_tag,
                    notify_prerelease: r.notify_prerelease != 0,
                })
                .collect();

            Ok((repos, total, clamped))
        }

        async fn subscribe_repo(
            &self,
            chat_id: ChatId,
            repo: &GitHubRepoInfo,
            max_subs_per_chat: usize,
            max_total_repos: usize,
        ) -> Result<SubscribeOutcome, AppError> {
            validate_repo_for_storage(repo)?;

            // Fast path: return AlreadyExists with zero writes if already subscribed.
            let already = self
                .db
                .prepare(
                    "SELECT 1 AS present \
                     FROM repos r \
                     INNER JOIN subscriptions s ON s.repo_id = r.id \
                     WHERE r.github_id = ?1 AND s.chat_id = ?2",
                )
                .bind(&[js_str(&repo.github_id), js_int(chat_id.0)])?
                .first::<ExistsRow>(None)
                .await?;
            if already.is_some_and(|r| r.present != 0) {
                return Ok(SubscribeOutcome::AlreadyExists);
            }

            if self.count_user_repos(chat_id).await? >= max_subs_per_chat {
                return Ok(SubscribeOutcome::ChatLimitReached);
            }

            let existing_repo = self
                .db
                .prepare("SELECT id FROM repos WHERE github_id = ?1")
                .bind(&[js_str(&repo.github_id)])?
                .first::<IdRow>(None)
                .await?;
            if existing_repo.is_none() {
                let global_cnt = self
                    .db
                    .prepare("SELECT COUNT(*) AS cnt FROM repos WHERE subscriber_count > 0")
                    .first::<CountRow>(None)
                    .await?
                    .map_or(0, |r| r.cnt.max(0) as usize);
                if global_cnt >= max_total_repos {
                    return Ok(SubscribeOutcome::GlobalLimitReached);
                }
            }

            let stable_id = repo.stable_release.as_ref().map_or("", |r| r.id.as_str());
            let stable_tag = repo
                .stable_release
                .as_ref()
                .map_or("", |r| r.tag_name.as_str());
            let latest_id = repo.latest_release.as_ref().map_or("", |r| r.id.as_str());
            let latest_tag = repo
                .latest_release
                .as_ref()
                .map_or("", |r| r.tag_name.as_str());
            let latest_is_pre = if repo
                .latest_release
                .as_ref()
                .is_some_and(|r| r.is_prerelease)
            {
                1_i64
            } else {
                0_i64
            };

            let repo_row = self
                .db
                .prepare(
                    "INSERT INTO repos \
                     (github_id, owner, name, url, stable_release_id, stable_release_tag, \
                      latest_release_id, latest_release_tag, latest_is_prerelease, checked_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, unixepoch()) \
                     ON CONFLICT(github_id) DO UPDATE SET \
                       owner = excluded.owner, \
                       name = excluded.name, \
                       url = excluded.url, \
                       stable_release_id = CASE WHEN repos.subscriber_count = 0 THEN excluded.stable_release_id ELSE repos.stable_release_id END, \
                       stable_release_tag = CASE WHEN repos.subscriber_count = 0 THEN excluded.stable_release_tag ELSE repos.stable_release_tag END, \
                       latest_release_id = CASE WHEN repos.subscriber_count = 0 THEN excluded.latest_release_id ELSE repos.latest_release_id END, \
                       latest_release_tag = CASE WHEN repos.subscriber_count = 0 THEN excluded.latest_release_tag ELSE repos.latest_release_tag END, \
                       latest_is_prerelease = CASE WHEN repos.subscriber_count = 0 THEN excluded.latest_is_prerelease ELSE repos.latest_is_prerelease END, \
                       checked_at = CASE WHEN repos.subscriber_count = 0 THEN unixepoch() ELSE repos.checked_at END \
                     RETURNING id",
                )
                .bind(&[
                    js_str(&repo.github_id),
                    js_str(&repo.owner),
                    js_str(&repo.name),
                    js_str(&repo.url),
                    js_str(stable_id),
                    js_str(stable_tag),
                    js_str(latest_id),
                    js_str(latest_tag),
                    js_int(latest_is_pre),
                ])?
                .first::<IdRow>(None)
                .await?
                .ok_or_else(|| AppError::Database("repo upsert returned no id".to_owned()))?;
            let repo_id = repo_row.id;

            let insert_res = self
                .db
                .prepare(
                    "INSERT OR IGNORE INTO subscriptions (chat_id, repo_id, notify_prerelease) \
                     SELECT ?1, id, 0 FROM repos WHERE id = ?2",
                )
                .bind(&[js_int(chat_id.0), js_int(repo_id)])?
                .run()
                .await?;

            if result_changes(&insert_res) == 0 {
                let exists_sub = self
                    .db
                    .prepare(
                        "SELECT 1 AS present FROM subscriptions \
                         WHERE chat_id = ?1 AND repo_id = ?2",
                    )
                    .bind(&[js_int(chat_id.0), js_int(repo_id)])?
                    .first::<ExistsRow>(None)
                    .await?;
                return Ok(if exists_sub.is_some_and(|r| r.present != 0) {
                    SubscribeOutcome::AlreadyExists
                } else {
                    SubscribeOutcome::RepoDeleted
                });
            }

            self.db
                .prepare("UPDATE repos SET subscriber_count = subscriber_count + 1 WHERE id = ?1")
                .bind(&[js_int(repo_id)])?
                .run()
                .await?;
            Ok(SubscribeOutcome::Added)
        }

        async fn unsubscribe_repo(
            &self,
            chat_id: ChatId,
            repo_id: RepoDbId,
        ) -> Result<(), AppError> {
            let delete_res = self
                .db
                .prepare("DELETE FROM subscriptions WHERE chat_id = ?1 AND repo_id = ?2")
                .bind(&[js_int(chat_id.0), js_int(repo_id.0)])?
                .run()
                .await?;
            if result_changes(&delete_res) == 0 {
                return Ok(());
            }

            let dec = self
                .db
                .prepare(
                    "UPDATE repos SET subscriber_count = MAX(0, subscriber_count - 1) \
                     WHERE id = ?1",
                )
                .bind(&[js_int(repo_id.0)])?;
            let gc = self
                .db
                .prepare(
                    "DELETE FROM repos \
                     WHERE id = ?1 AND subscriber_count <= 0 \
                       AND NOT EXISTS (SELECT 1 FROM notification_jobs WHERE repo_id = ?1)",
                )
                .bind(&[js_int(repo_id.0)])?;
            self.db.batch(vec![dec, gc]).await?;
            Ok(())
        }

        async fn set_notify_prerelease(
            &self,
            chat_id: ChatId,
            repo_id: RepoDbId,
            enable: bool,
        ) -> Result<(), AppError> {
            let flag = if enable { 1_i64 } else { 0_i64 };
            self.db
                .prepare(
                    "UPDATE subscriptions SET notify_prerelease = ?1 \
                     WHERE chat_id = ?2 AND repo_id = ?3 AND notify_prerelease != ?1",
                )
                .bind(&[js_int(flag), js_int(chat_id.0), js_int(repo_id.0)])?
                .run()
                .await?;
            Ok(())
        }

        async fn purge_chats(&self, chat_ids: &[ChatId]) -> Result<usize, AppError> {
            if chat_ids.is_empty() {
                return Ok(0);
            }

            let mut stmts = Vec::with_capacity(chat_ids.len().saturating_mul(3).saturating_add(1));
            for chat_id in chat_ids {
                stmts.push(
                    self.db
                        .prepare(
                            "UPDATE repos SET subscriber_count = MAX(0, subscriber_count - 1) \
                             WHERE id IN (SELECT repo_id FROM subscriptions WHERE chat_id = ?1)",
                        )
                        .bind(&[js_int(chat_id.0)])?,
                );
                stmts.push(
                    self.db
                        .prepare("DELETE FROM subscriptions WHERE chat_id = ?1")
                        .bind(&[js_int(chat_id.0)])?,
                );
                stmts.push(
                    self.db
                        .prepare("DELETE FROM users WHERE chat_id = ?1")
                        .bind(&[js_int(chat_id.0)])?,
                );
            }
            stmts.push(self.db.prepare(
                "DELETE FROM repos \
                 WHERE subscriber_count <= 0 \
                   AND NOT EXISTS (SELECT 1 FROM notification_jobs WHERE repo_id = repos.id)",
            ));

            self.db.batch(stmts).await?;
            Ok(chat_ids.len())
        }

        async fn purge_deleted_repos(&self, repo_ids: &[RepoDbId]) -> Result<usize, AppError> {
            let capped = &repo_ids[..repo_ids.len().min(MAX_PURGE_REPOS_PER_RUN)];
            if capped.is_empty() {
                return Ok(0);
            }

            let mut stmts = Vec::with_capacity(capped.len());
            for repo_id in capped {
                stmts.push(
                    self.db
                        .prepare("DELETE FROM repos WHERE id = ?1")
                        .bind(&[js_int(repo_id.0)])?,
                );
            }
            self.db.batch(stmts).await?;
            Ok(capped.len())
        }

        async fn acquire_sync_lease(
            &self,
            now_ts: i64,
            lease_secs: i64,
            owner_token: &str,
        ) -> Result<bool, AppError> {
            let lease_until = now_ts.saturating_add(lease_secs);
            let res = self
                .db
                .prepare(
                    "UPDATE sync_locks SET lease_until = ?1, owner_token = ?2 \
                     WHERE id = 1 AND lease_until <= ?3",
                )
                .bind(&[js_int(lease_until), js_str(owner_token), js_int(now_ts)])?
                .run()
                .await?;
            Ok(result_changes(&res) > 0)
        }

        async fn release_sync_lease(&self, owner_token: &str) -> Result<(), AppError> {
            self.db
                .prepare(
                    "UPDATE sync_locks SET lease_until = 0, owner_token = '' \
                     WHERE id = 1 AND owner_token = ?1",
                )
                .bind(&[js_str(owner_token)])?
                .run()
                .await?;
            Ok(())
        }

        async fn fetch_due_repos(
            &self,
            limit: usize,
            now_ts: i64,
            min_poll_interval_secs: i64,
        ) -> Result<Vec<StoredRepoState>, AppError> {
            if limit == 0 {
                return Ok(Vec::new());
            }
            let stale_before = now_ts.saturating_sub(min_poll_interval_secs);
            let rows = self
                .db
                .prepare(
                    "SELECT id, owner, name, url, stable_release_id, stable_release_tag, \
                            latest_release_id, latest_release_tag, latest_is_prerelease, \
                            last_notified_at \
                     FROM repos \
                     WHERE subscriber_count > 0 AND checked_at <= ?1 \
                     ORDER BY checked_at ASC \
                     LIMIT ?2",
                )
                .bind(&[js_int(stale_before), js_usize(limit)])?
                .all()
                .await?
                .results::<StoredRepoRow>()?;

            Ok(rows
                .into_iter()
                .map(|r| StoredRepoState {
                    id: RepoDbId(r.id),
                    owner: r.owner,
                    name: r.name,
                    url: r.url,
                    stable_release_id: r.stable_release_id,
                    stable_release_tag: r.stable_release_tag,
                    latest_release_id: r.latest_release_id,
                    latest_release_tag: r.latest_release_tag,
                    latest_is_prerelease: r.latest_is_prerelease != 0,
                    last_notified_at: r.last_notified_at,
                })
                .collect())
        }

        async fn apply_repo_updates(
            &self,
            checked_ids: &[RepoDbId],
            updated_repos: &[(RepoDbId, GitHubRepoInfo)],
            new_jobs: &[NewReleaseNotification],
            now_ts: i64,
        ) -> Result<(), AppError> {
            for (_, info) in updated_repos {
                validate_repo_for_storage(info)?;
            }

            let mut job_slots = 0_usize;
            if !new_jobs.is_empty() {
                let expired_before = now_ts.saturating_sub(JOB_TTL_SECS);
                self.db
                    .prepare("DELETE FROM notification_jobs WHERE created_at < ?1")
                    .bind(&[js_int(expired_before)])?
                    .run()
                    .await?;
                let pending_count = self
                    .db
                    .prepare("SELECT COUNT(*) AS cnt FROM notification_jobs")
                    .first::<CountRow>(None)
                    .await?
                    .map_or(0, |r| r.cnt.max(0) as usize);
                job_slots = MAX_PENDING_JOBS.saturating_sub(pending_count);
            }

            let jobs_to_insert = &new_jobs[..new_jobs.len().min(job_slots)];
            let mut stmts = Vec::with_capacity(
                checked_ids.len()
                    + updated_repos.len()
                    + jobs_to_insert.len().saturating_mul(3)
                    + 1,
            );

            for repo_id in checked_ids {
                stmts.push(
                    self.db
                        .prepare("UPDATE repos SET checked_at = ?1 WHERE id = ?2")
                        .bind(&[js_int(now_ts), js_int(repo_id.0)])?,
                );
            }

            for (repo_id, info) in updated_repos {
                let stable_id = info.stable_release.as_ref().map_or("", |r| r.id.as_str());
                let stable_tag = info
                    .stable_release
                    .as_ref()
                    .map_or("", |r| r.tag_name.as_str());
                let latest_id = info.latest_release.as_ref().map_or("", |r| r.id.as_str());
                let latest_tag = info
                    .latest_release
                    .as_ref()
                    .map_or("", |r| r.tag_name.as_str());
                let latest_is_pre = if info
                    .latest_release
                    .as_ref()
                    .is_some_and(|r| r.is_prerelease)
                {
                    1_i64
                } else {
                    0_i64
                };

                stmts.push(
                    self.db
                        .prepare(
                            "UPDATE repos SET \
                               owner = ?1, name = ?2, url = ?3, \
                               stable_release_id = ?4, stable_release_tag = ?5, \
                               latest_release_id = ?6, latest_release_tag = ?7, \
                               latest_is_prerelease = ?8, checked_at = ?9 \
                             WHERE id = ?10",
                        )
                        .bind(&[
                            js_str(&info.owner),
                            js_str(&info.name),
                            js_str(&info.url),
                            js_str(stable_id),
                            js_str(stable_tag),
                            js_str(latest_id),
                            js_str(latest_tag),
                            js_int(latest_is_pre),
                            js_int(now_ts),
                            js_int(repo_id.0),
                        ])?,
                );
            }

            for job in jobs_to_insert {
                let is_pre = if job.is_prerelease { 1_i64 } else { 0_i64 };
                // Coalesce any older pending job for the same (repo, prerelease flag).
                stmts.push(
                    self.db
                        .prepare(
                            "DELETE FROM notification_jobs \
                             WHERE repo_id = ?1 AND is_prerelease = ?2 AND release_id != ?3",
                        )
                        .bind(&[
                            js_int(job.repo_id.0),
                            js_int(is_pre),
                            js_str(&job.release_id),
                        ])?,
                );
                stmts.push(
                    self.db
                        .prepare(
                            "INSERT OR IGNORE INTO notification_jobs \
                             (repo_id, repo_name, repo_url, release_id, release_tag, \
                              is_prerelease, cursor_chat_id, next_attempt_at, last_served_at, \
                              retry_count, delivered_ahead) \
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, 0, 0, '')",
                        )
                        .bind(&[
                            js_int(job.repo_id.0),
                            js_str(&job.repo_name),
                            js_str(&job.repo_url),
                            js_str(&job.release_id),
                            js_str(&job.release_tag),
                            js_int(is_pre),
                            js_int(MIN_CURSOR_CHAT_ID),
                        ])?,
                );
                stmts.push(
                    self.db
                        .prepare("UPDATE repos SET last_notified_at = ?1 WHERE id = ?2")
                        .bind(&[js_int(now_ts), js_int(job.repo_id.0)])?,
                );
            }

            // Bounded GC for stale unsubscribed users rows (prevents unbounded growth from /start).
            let prune_before = now_ts.saturating_sub(USER_PRUNE_AGE_SECS);
            stmts.push(
                self.db
                    .prepare(
                        "DELETE FROM users WHERE chat_id IN (\
                           SELECT u.chat_id FROM users u \
                           WHERE u.awaiting_add = 0 \
                             AND u.rl_window_start < ?1 \
                             AND NOT EXISTS (SELECT 1 FROM subscriptions s WHERE s.chat_id = u.chat_id) \
                           LIMIT 20\
                         )",
                    )
                    .bind(&[js_int(prune_before)])?,
            );

            self.db.batch(stmts).await?;
            Ok(())
        }

        async fn fetch_pending_jobs(
            &self,
            limit: usize,
            now_ts: i64,
        ) -> Result<Vec<NotificationJob>, AppError> {
            if limit == 0 {
                return Ok(Vec::new());
            }
            let rows = self
                .db
                .prepare(
                    "SELECT id, repo_id, repo_name, repo_url, release_id, release_tag, \
                            is_prerelease, cursor_chat_id, next_attempt_at, last_served_at, \
                            retry_count, delivered_ahead \
                     FROM notification_jobs \
                     WHERE next_attempt_at <= ?1 \
                     ORDER BY last_served_at ASC, id ASC \
                     LIMIT ?2",
                )
                .bind(&[js_int(now_ts), js_usize(limit)])?
                .all()
                .await?
                .results::<JobRow>()?;

            Ok(rows
                .into_iter()
                .map(|r| NotificationJob {
                    id: r.id,
                    repo_id: RepoDbId(r.repo_id),
                    repo_name: r.repo_name,
                    repo_url: r.repo_url,
                    release_id: r.release_id,
                    release_tag: r.release_tag,
                    is_prerelease: r.is_prerelease != 0,
                    cursor_chat_id: r.cursor_chat_id,
                    next_attempt_at: r.next_attempt_at,
                    last_served_at: r.last_served_at,
                    retry_count: r.retry_count.max(0) as u32,
                    delivered_ahead: parse_delivered_ahead(&r.delivered_ahead),
                })
                .collect())
        }

        async fn fetch_job_subscribers(
            &self,
            repo_id: RepoDbId,
            is_prerelease: bool,
            after_chat_id: i64,
            limit: usize,
        ) -> Result<Vec<ChatId>, AppError> {
            if limit == 0 {
                return Ok(Vec::new());
            }

            let stmt = if is_prerelease {
                self.db
                    .prepare(
                        "SELECT chat_id FROM subscriptions \
                         WHERE repo_id = ?1 AND chat_id > ?2 AND notify_prerelease = 1 \
                         ORDER BY chat_id ASC \
                         LIMIT ?3",
                    )
                    .bind(&[js_int(repo_id.0), js_int(after_chat_id), js_usize(limit)])?
            } else {
                self.db
                    .prepare(
                        "SELECT chat_id FROM subscriptions \
                         WHERE repo_id = ?1 AND chat_id > ?2 \
                         ORDER BY chat_id ASC \
                         LIMIT ?3",
                    )
                    .bind(&[js_int(repo_id.0), js_int(after_chat_id), js_usize(limit)])?
            };

            let rows = stmt.all().await?.results::<ChatIdRow>()?;
            Ok(rows.into_iter().map(|r| ChatId(r.chat_id)).collect())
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
            let cursor_val = new_cursor.unwrap_or(MIN_CURSOR_CHAT_ID);
            let encoded_ahead = encode_delivered_ahead(delivered_ahead, cursor_val);
            self.db
                .prepare(
                    "UPDATE notification_jobs SET \
                       cursor_chat_id = MAX(cursor_chat_id, ?1), \
                       next_attempt_at = ?2, \
                       last_served_at = ?3, \
                       retry_count = ?4, \
                       delivered_ahead = ?5 \
                     WHERE id = ?6",
                )
                .bind(&[
                    js_int(cursor_val),
                    js_int(next_attempt_at),
                    js_int(last_served_at),
                    js_int(i64::from(retry_count)),
                    js_str(&encoded_ahead),
                    js_int(job_id),
                ])?
                .run()
                .await?;
            Ok(())
        }

        async fn complete_job(&self, job_id: i64) -> Result<(), AppError> {
            self.db
                .prepare("DELETE FROM notification_jobs WHERE id = ?1")
                .bind(&[js_int(job_id)])?
                .run()
                .await?;
            Ok(())
        }

        async fn get_stats(&self) -> Result<BotStats, AppError> {
            let users_stmt = self
                .db
                .prepare("SELECT COUNT(DISTINCT chat_id) AS cnt FROM subscriptions");
            let repos_stmt = self
                .db
                .prepare("SELECT COUNT(*) AS cnt FROM repos WHERE subscriber_count > 0");
            let results = self.db.batch(vec![users_stmt, repos_stmt]).await?;

            let unique_users = results
                .first()
                .and_then(|r| r.results::<CountRow>().ok())
                .and_then(|mut rows| rows.pop())
                .map_or(0, |r| r.cnt.max(0) as u64);

            let unique_repos = results
                .get(1)
                .and_then(|r| r.results::<CountRow>().ok())
                .and_then(|mut rows| rows.pop())
                .map_or(0, |r| r.cnt.max(0) as u64);

            Ok(BotStats {
                unique_users,
                unique_repos,
            })
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub use d1_impl::D1Store;
