# github-release-bot

A pure-Rust (`#![forbid(unsafe_code)]`, `wasm32-unknown-unknown`) Telegram bot for monitoring GitHub repository releases, built for **Cloudflare Workers** + a single **Cloudflare D1** database.

Inspired by [`chofnar/release-bot`](https://github.com/chofnar/release-bot) with full feature parity and engineered to run at **100,000-user scale on a Cloudflare Free Account**.

## Highlights

- **100% Pure Rust (`edition = "2024"`, `rustc 1.101+`)** — compiled with `lto = "fat"`, `opt-level = "s"`, `panic = "abort"`, and zero regex tables for tiny Wasm size and sub-2ms CPU execution.
- **Full `release-bot` Feature Parity**:
  - `/start`, `/about`, and unknown-command menu fallback
  - Persistent `Add a repo` flow (stored in D1, survives isolate restarts)
  - Zero-regex `RepoSlug::parse` supporting `owner/repo`, `https://github.com/owner/repo`, `github.com:owner/repo`, trailing `/`, and `.git`
  - Paginated `See all repos` inline list (`[Repo URL] [Tag URL or N/A] [Pre: ✔️/❌] [🗑️]`)
  - In-place page refresh on prerelease toggle and delete (with automatic page clamping)
  - Release & prerelease notifications with `"Check it out"` URL button
  - Automatic cleanup of deleted/private GitHub repos (`NOT_FOUND`) and blocked/deleted Telegram chats (`403`/`400`)
  - Authenticated `POST /stats`, `POST /updateRepos`, and `POST /setup-webhook` endpoints + native Cron Trigger (`* * * * *`)
- **100k-User Cloudflare Free-Tier Architecture & Security Hardening**:
  - Normalized D1 schema with foreign-key cascades (`users`, `repos`, `subscriptions WITHOUT ROWID`, `notification_jobs` with deduplication/backoff/fairness, `sync_locks` lease)
  - Parameterized multi-repo GitHub GraphQL batching (GraphQL variables prevent query injection; enforces `isPrivate == false` and `visibility == "PUBLIC"` on subscribe and poll; strict top-level `NOT_FOUND` purge guard)
  - Canonical `https://github.com/{owner}/{name}` URL validation and RFC 3986 percent-encoding on `/releases/tag/{tag}` buttons
  - Group-chat admin verification (`getChatMember`), `(chat_id, user_id)`-scoped `awaiting_add` cleared after add, per-chat/global repo caps, and fixed-window rate limiting
  - Leased, fair round-robin fan-out with per-wave HTTP `429` backoff and `delivered_ahead` deduplication, strictly capped below Cloudflare Free Plan limits
  - Constant-time SHA-256 secret verification, streaming body size caps (`256 B` admin / `256 KiB` webhook), tokenless `/webhook` route, secret redaction in logs/errors, `invocation_logs: false`, `traces.enabled: false`, and `preview_urls: false`

## Local Development & Verification

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo clippy --target wasm32-unknown-unknown -- -D warnings
cargo test
worker-build --release
wrangler d1 migrations apply DB --local
```

## Runtime Vars (`wrangler.jsonc`)

| Var | Default | Description |
| --- | --- | --- |
| `LIMIT` | `5` | Repos shown per inline list page |
| `GQL_BATCH_SIZE` | `50` | Repos packed per aliased GraphQL batch |
| `MAX_GQL_BATCHES_PER_RUN` | `1` | Max GraphQL batches per sync tick |
| `MAX_NOTIFICATIONS_PER_RUN` | `35` | Max Telegram sends per sync tick |
| `MIN_POLL_INTERVAL_SECS` | `900` | Minimum interval between polls of the same repo |
| `MAX_SUBS_PER_CHAT` | `50` | Max watched repos per chat |
| `MAX_TOTAL_REPOS` | `10000` | Global unique watched repo cap |

## Secrets Configuration

Set these secrets on your deployed Worker via Wrangler (never commit secret values):

```powershell
wrangler secret put TELEGRAM_BOT_TOKEN
wrangler secret put GITHUB_GQL_TOKEN
wrangler secret put SUPER_SECRET_TOKEN
wrangler secret put WEBHOOK_SECRET_TOKEN
```

## Register the Telegram Webhook

Once secrets are configured, invoke `/setup-webhook` with your `SUPER_SECRET_TOKEN` in the request body (when `WEBHOOK_SECRET_TOKEN` is set, this automatically registers the tokenless `/webhook` URL):

```powershell
Invoke-RestMethod -Method Post -Uri "https://<your-worker>.workers.dev/setup-webhook" -Body "<SUPER_SECRET_TOKEN>"
```

## HTTP Endpoints

| Method | Path | Auth | Description |
| --- | --- | --- | --- |
| `GET` | `/health` | None | Health check (`ok`) |
| `POST` | `/webhook` | `X-Telegram-Bot-Api-Secret-Token` (preferred, tokenless URL) | Telegram webhook handler |
| `POST` | `/bot/:token` | Path token + optional `X-Telegram-Bot-Api-Secret-Token` | Legacy Telegram webhook handler |
| `POST` | `/stats` | Body = `SUPER_SECRET_TOKEN` (<= 256 B) | Active user & unique repo counts |
| `POST` | `/updateRepos` | Body = `SUPER_SECRET_TOKEN` (<= 256 B) | Trigger one leased poll + fan-out cycle |
| `POST` | `/setup-webhook` | Body = `SUPER_SECRET_TOKEN` (<= 256 B) | Configure Telegram `setWebhook` |

## License

MIT — see [LICENSE](LICENSE).
