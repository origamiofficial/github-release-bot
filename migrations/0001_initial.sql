-- Per-chat bot conversation state (replaces Go's volatile in-memory AwaitingAddRepo map)
CREATE TABLE IF NOT EXISTS users (
    chat_id INTEGER PRIMARY KEY,
    awaiting_add INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);

-- Deduplicated GitHub repositories watched by >= 1 user
CREATE TABLE IF NOT EXISTS repos (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    github_id TEXT NOT NULL UNIQUE,
    owner TEXT NOT NULL,
    name TEXT NOT NULL,
    url TEXT NOT NULL,
    stable_release_id TEXT NOT NULL DEFAULT '',
    stable_release_tag TEXT NOT NULL DEFAULT '',
    latest_release_id TEXT NOT NULL DEFAULT '',
    latest_release_tag TEXT NOT NULL DEFAULT '',
    latest_is_prerelease INTEGER NOT NULL DEFAULT 0,
    subscriber_count INTEGER NOT NULL DEFAULT 0,
    checked_at INTEGER NOT NULL DEFAULT 0
);

-- Index for round-robin polling of active watched repos without full-table scans
CREATE INDEX IF NOT EXISTS idx_repos_poll
    ON repos (checked_at ASC)
    WHERE subscriber_count > 0;

-- Case-insensitive lookup by owner/name
CREATE INDEX IF NOT EXISTS idx_repos_slug
    ON repos (owner COLLATE NOCASE, name COLLATE NOCASE);

-- Ultra-compact (~20B/row) clustered join table
CREATE TABLE IF NOT EXISTS subscriptions (
    chat_id INTEGER NOT NULL,
    repo_id INTEGER NOT NULL,
    notify_prerelease INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (chat_id, repo_id)
) WITHOUT ROWID;

-- Covering index for cursor-based notification fan-out (seeks directly to cursor_chat_id)
CREATE INDEX IF NOT EXISTS idx_subs_fanout
    ON subscriptions (repo_id, chat_id, notify_prerelease);

-- Cursor-based broadcast queue so a 5,000-subscriber release drains safely across Cron ticks.
-- Uses -9000000000000000 (exact in IEEE-754 f64 across JS/Wasm D1 FFI) instead of i64::MIN.
CREATE TABLE IF NOT EXISTS notification_jobs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id INTEGER NOT NULL,
    repo_name TEXT NOT NULL,
    repo_url TEXT NOT NULL,
    release_tag TEXT NOT NULL,
    is_prerelease INTEGER NOT NULL,
    cursor_chat_id INTEGER NOT NULL DEFAULT -9000000000000000,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE INDEX IF NOT EXISTS idx_jobs_order ON notification_jobs (id ASC);
