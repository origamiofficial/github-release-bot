-- Security hardening migration: group-admin awaiting state, rate limits,
-- per-repo notify cooldown, FK cascades, job deduplication/backoff/fairness,
-- and singleton sync lease.

ALTER TABLE users ADD COLUMN awaiting_user_id INTEGER NOT NULL DEFAULT 0;
ALTER TABLE users ADD COLUMN rl_window_start INTEGER NOT NULL DEFAULT 0;
ALTER TABLE users ADD COLUMN rl_count INTEGER NOT NULL DEFAULT 0;

ALTER TABLE repos ADD COLUMN last_notified_at INTEGER NOT NULL DEFAULT 0;
CREATE INDEX IF NOT EXISTS idx_repos_zero_subs
    ON repos (id)
    WHERE subscriber_count = 0;

CREATE TABLE subscriptions_new (
    chat_id INTEGER NOT NULL,
    repo_id INTEGER NOT NULL,
    notify_prerelease INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (chat_id, repo_id),
    FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE
) WITHOUT ROWID;

INSERT INTO subscriptions_new (chat_id, repo_id, notify_prerelease)
    SELECT s.chat_id, s.repo_id, s.notify_prerelease
    FROM subscriptions s
    INNER JOIN repos r ON r.id = s.repo_id;

DROP TABLE subscriptions;
ALTER TABLE subscriptions_new RENAME TO subscriptions;

CREATE INDEX IF NOT EXISTS idx_subs_fanout
    ON subscriptions (repo_id, chat_id, notify_prerelease);

CREATE TABLE notification_jobs_new (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id INTEGER NOT NULL,
    repo_name TEXT NOT NULL,
    repo_url TEXT NOT NULL,
    release_id TEXT NOT NULL DEFAULT '',
    release_tag TEXT NOT NULL,
    is_prerelease INTEGER NOT NULL,
    cursor_chat_id INTEGER NOT NULL DEFAULT -9000000000000000,
    next_attempt_at INTEGER NOT NULL DEFAULT 0,
    last_served_at INTEGER NOT NULL DEFAULT 0,
    retry_count INTEGER NOT NULL DEFAULT 0,
    delivered_ahead TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE
);

INSERT INTO notification_jobs_new (
    id, repo_id, repo_name, repo_url, release_id, release_tag,
    is_prerelease, cursor_chat_id, created_at
)
    SELECT j.id, j.repo_id, j.repo_name, j.repo_url,
           'legacy:' || j.id || ':' || j.release_tag,
           j.release_tag, j.is_prerelease, j.cursor_chat_id, j.created_at
    FROM notification_jobs j
    INNER JOIN repos r ON r.id = j.repo_id;

DROP TABLE notification_jobs;
ALTER TABLE notification_jobs_new RENAME TO notification_jobs;

CREATE UNIQUE INDEX IF NOT EXISTS idx_jobs_dedup
    ON notification_jobs (repo_id, release_id);

CREATE INDEX IF NOT EXISTS idx_jobs_schedule
    ON notification_jobs (next_attempt_at ASC, last_served_at ASC, id ASC);

CREATE TABLE IF NOT EXISTS sync_locks (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    lease_until INTEGER NOT NULL DEFAULT 0,
    owner_token TEXT NOT NULL DEFAULT ''
);

INSERT OR IGNORE INTO sync_locks (id, lease_until, owner_token) VALUES (1, 0, '');
