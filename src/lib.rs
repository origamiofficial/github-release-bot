//! Pure-Rust GitHub release notification Telegram bot on Cloudflare Workers & D1.

#![forbid(unsafe_code)]

pub mod bot;
pub mod consts;
pub mod db;
pub mod domain;
pub mod error;
pub mod github;
pub mod observability;
pub mod security;
pub mod telegram;

#[cfg(target_arch = "wasm32")]
mod worker_entry {
    use futures_util::StreamExt;
    use worker::{Context, Env, Request, Response, Result, ScheduleContext, ScheduledEvent, event};

    use crate::bot::{BotConfig, SyncConfig, handle_telegram_update, run_sync_cycle};
    use crate::consts::{
        DEFAULT_GQL_BATCH_SIZE, DEFAULT_MAX_GQL_BATCHES_PER_RUN, DEFAULT_MAX_NOTIFICATIONS_PER_RUN,
        DEFAULT_MAX_SUBS_PER_CHAT, DEFAULT_MAX_TOTAL_REPOS, DEFAULT_MIN_POLL_INTERVAL_SECS,
        DEFAULT_PAGE_LIMIT, INCORRECT_TOKEN_ERROR, MAX_ADMIN_TOKEN_BYTES, MAX_WEBHOOK_BODY_BYTES,
        REPOS_UPDATED_OK,
    };
    use crate::db::{D1Store, RepositoryStore};
    use crate::github::WorkerGitHubClient;
    use crate::observability::{log_error, log_info};
    use crate::security::{
        constant_time_eq, redact_secrets, verify_webhook_auth, verify_webhook_secret_header,
    };
    use crate::telegram::{SetWebhookParams, TelegramGateway, Update, WorkerTelegramClient};

    enum BodyReadError {
        TooLarge,
        InvalidUtf8,
        Io(String),
    }

    async fn read_bounded_text(
        req: &mut Request,
        max_bytes: usize,
    ) -> std::result::Result<String, BodyReadError> {
        if let Some(cl_header) = req.headers().get("Content-Length").ok().flatten()
            && let Ok(declared_len) = cl_header.trim().parse::<usize>()
            && declared_len > max_bytes
        {
            return Err(BodyReadError::TooLarge);
        }

        if req.inner().body().is_none() {
            return Ok(String::new());
        }

        let mut stream = req
            .stream()
            .map_err(|err| BodyReadError::Io(err.to_string()))?;
        let mut buf: Vec<u8> = Vec::with_capacity(max_bytes.min(4096));

        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res.map_err(|err| BodyReadError::Io(err.to_string()))?;
            if buf.len().saturating_add(chunk.len()) > max_bytes {
                return Err(BodyReadError::TooLarge);
            }
            buf.extend_from_slice(&chunk);
        }

        String::from_utf8(buf).map_err(|_| BodyReadError::InvalidUtf8)
    }

    fn get_env_str(env: &Env, name: &str) -> Option<String> {
        env.secret(name)
            .ok()
            .map(|s| s.to_string())
            .or_else(|| env.var(name).ok().map(|v| v.to_string()))
    }

    fn get_github_token(env: &Env) -> Option<String> {
        get_env_str(env, "GITHUB_GQL_TOKEN").or_else(|| get_env_str(env, "GRAPHQL_TOKEN"))
    }

    fn get_env_usize(env: &Env, name: &str, default: usize) -> usize {
        env.var(name)
            .ok()
            .and_then(|v| v.to_string().parse::<usize>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(default)
    }

    fn get_env_i64(env: &Env, name: &str, default: i64) -> i64 {
        env.var(name)
            .ok()
            .and_then(|v| v.to_string().parse::<i64>().ok())
            .filter(|v| *v >= 0)
            .unwrap_or(default)
    }

    fn load_bot_config(env: &Env) -> BotConfig {
        BotConfig {
            page_limit: get_env_usize(env, "LIMIT", DEFAULT_PAGE_LIMIT),
            max_subs_per_chat: get_env_usize(env, "MAX_SUBS_PER_CHAT", DEFAULT_MAX_SUBS_PER_CHAT),
            max_total_repos: get_env_usize(env, "MAX_TOTAL_REPOS", DEFAULT_MAX_TOTAL_REPOS),
        }
    }

    fn load_sync_config(env: &Env) -> SyncConfig {
        SyncConfig {
            gql_batch_size: get_env_usize(env, "GQL_BATCH_SIZE", DEFAULT_GQL_BATCH_SIZE),
            max_gql_batches_per_run: get_env_usize(
                env,
                "MAX_GQL_BATCHES_PER_RUN",
                DEFAULT_MAX_GQL_BATCHES_PER_RUN,
            ),
            max_notifications_per_run: get_env_usize(
                env,
                "MAX_NOTIFICATIONS_PER_RUN",
                DEFAULT_MAX_NOTIFICATIONS_PER_RUN,
            ),
            min_poll_interval_secs: get_env_i64(
                env,
                "MIN_POLL_INTERVAL_SECS",
                DEFAULT_MIN_POLL_INTERVAL_SECS,
            ),
        }
    }

    fn make_lease_owner(prefix: &str, now_ms: u64, seq_hint: usize) -> String {
        format!("{prefix}-{now_ms}-{seq_hint}")
    }

    enum AdminAuth {
        Ok(String),
        Reject(Response),
    }

    async fn read_and_verify_admin_token(
        req: &mut Request,
        env: &Env,
        event_name: &str,
        reject_status: u16,
    ) -> Result<AdminAuth> {
        let expected = get_env_str(env, "SUPER_SECRET_TOKEN").unwrap_or_default();
        if expected.is_empty() {
            log_error(event_name, "missing SUPER_SECRET_TOKEN");
            return Ok(AdminAuth::Reject(Response::error("misconfigured", 500)?));
        }

        let provided = match read_bounded_text(req, MAX_ADMIN_TOKEN_BYTES).await {
            Ok(text) => text,
            Err(BodyReadError::TooLarge) => {
                log_error(event_name, "rejected oversized admin token body");
                return Ok(AdminAuth::Reject(Response::error(
                    "payload too large",
                    413,
                )?));
            }
            Err(BodyReadError::InvalidUtf8) => {
                log_error(event_name, "rejected invalid utf-8 admin token body");
                return Ok(AdminAuth::Reject(Response::error("bad request", 400)?));
            }
            Err(BodyReadError::Io(err)) => {
                log_error(event_name, &redact_secrets(&err, &[expected.as_str()]));
                return Ok(AdminAuth::Reject(Response::error("bad request", 400)?));
            }
        };

        if !constant_time_eq(&provided, &expected) {
            log_error(event_name, INCORRECT_TOKEN_ERROR);
            let resp = if reject_status == 200 {
                Response::ok(INCORRECT_TOKEN_ERROR)?
            } else {
                Response::error(INCORRECT_TOKEN_ERROR, reject_status)?
            };
            return Ok(AdminAuth::Reject(resp));
        }

        Ok(AdminAuth::Ok(expected))
    }

    async fn handle_webhook_update(
        mut req: Request,
        env: Env,
        bot_token: String,
        webhook_secret: Option<String>,
    ) -> Result<Response> {
        let body = match read_bounded_text(&mut req, MAX_WEBHOOK_BODY_BYTES).await {
            Ok(text) => text,
            Err(BodyReadError::TooLarge) => {
                log_error("webhook_body", "payload exceeded max size");
                return Response::error("payload too large", 413);
            }
            Err(BodyReadError::InvalidUtf8) => {
                log_error("webhook_body", "invalid utf-8 payload");
                return Response::ok("ok");
            }
            Err(BodyReadError::Io(err)) => {
                let ws = webhook_secret.as_deref().unwrap_or("");
                log_error("webhook_body", &redact_secrets(&err, &[&bot_token, ws]));
                return Response::ok("ok");
            }
        };

        let update: Update = match serde_json::from_str(&body) {
            Ok(u) => u,
            Err(err) => {
                log_error("webhook_parse", &err.to_string());
                return Response::ok("ok");
            }
        };

        let Some(gh_token) = get_github_token(&env) else {
            log_error("webhook", "missing GITHUB_GQL_TOKEN");
            return Response::ok("ok");
        };

        let secrets = [
            bot_token.as_str(),
            gh_token.as_str(),
            webhook_secret.as_deref().unwrap_or(""),
        ];
        let db = env.d1("DB")?;
        let store = D1Store::new(&db);
        let github = WorkerGitHubClient::new(gh_token.clone());
        let telegram = WorkerTelegramClient::new(bot_token.clone());
        let now_ts = (worker::Date::now().as_millis() / 1000) as i64;

        if let Err(err) = handle_telegram_update(
            &store,
            &github,
            &telegram,
            update,
            load_bot_config(&env),
            now_ts,
        )
        .await
        {
            log_error(
                "webhook_handler",
                &redact_secrets(&err.to_string(), &secrets),
            );
        }

        // Always return 200 OK to prevent Telegram retry storms.
        Response::ok("ok")
    }

    #[event(fetch)]
    pub async fn fetch(mut req: Request, env: Env, _ctx: Context) -> Result<Response> {
        let method = req.method();
        let url = req.url()?;
        let path = url.path().to_owned();

        if method == worker::Method::Get && path == "/health" {
            return Response::ok("ok");
        }

        // Preferred tokenless webhook route authenticated via X-Telegram-Bot-Api-Secret-Token.
        if method == worker::Method::Post && path == "/webhook" {
            let Some(bot_token) = get_env_str(&env, "TELEGRAM_BOT_TOKEN") else {
                log_error("webhook", "missing TELEGRAM_BOT_TOKEN");
                return Response::error("misconfigured", 500);
            };
            let webhook_secret = get_env_str(&env, "WEBHOOK_SECRET_TOKEN");
            let header_secret = req
                .headers()
                .get("X-Telegram-Bot-Api-Secret-Token")
                .ok()
                .flatten();

            if !verify_webhook_secret_header(header_secret.as_deref(), webhook_secret.as_deref()) {
                log_error("webhook_auth", "rejected unauthorized /webhook request");
                return Response::error("unauthorized", 401);
            }

            return handle_webhook_update(req, env, bot_token, webhook_secret).await;
        }

        // Legacy webhook route (token in URL path + optional secret header).
        if method == worker::Method::Post
            && let Some(path_token) = path.strip_prefix("/bot/")
        {
            let Some(bot_token) = get_env_str(&env, "TELEGRAM_BOT_TOKEN") else {
                log_error("webhook", "missing TELEGRAM_BOT_TOKEN");
                return Response::error("misconfigured", 500);
            };
            let webhook_secret = get_env_str(&env, "WEBHOOK_SECRET_TOKEN");
            let header_secret = req
                .headers()
                .get("X-Telegram-Bot-Api-Secret-Token")
                .ok()
                .flatten();

            if !verify_webhook_auth(
                path_token,
                &bot_token,
                header_secret.as_deref(),
                webhook_secret.as_deref(),
            ) {
                log_error("webhook_auth", "rejected unauthorized webhook request");
                return Response::error("unauthorized", 401);
            }

            return handle_webhook_update(req, env, bot_token, webhook_secret).await;
        }

        if method == worker::Method::Post && path == "/stats" {
            let expected =
                match read_and_verify_admin_token(&mut req, &env, "stats_auth", 200).await? {
                    AdminAuth::Ok(secret) => secret,
                    AdminAuth::Reject(resp) => return Ok(resp),
                };

            let db = env.d1("DB")?;
            let store = D1Store::new(&db);
            return match store.get_stats().await {
                Ok(stats) => Response::ok(format!(
                    "Currently serving {} users, watching {} unique repos",
                    stats.unique_users, stats.unique_repos
                )),
                Err(err) => {
                    log_error(
                        "stats_query",
                        &redact_secrets(&err.to_string(), &[expected.as_str()]),
                    );
                    Response::ok("Something went wrong querying the database")
                }
            };
        }

        if method == worker::Method::Post && path == "/updateRepos" {
            let expected =
                match read_and_verify_admin_token(&mut req, &env, "update_auth", 200).await? {
                    AdminAuth::Ok(secret) => secret,
                    AdminAuth::Reject(resp) => return Ok(resp),
                };

            let Some(bot_token) = get_env_str(&env, "TELEGRAM_BOT_TOKEN") else {
                return Response::error("missing TELEGRAM_BOT_TOKEN", 500);
            };
            let Some(gh_token) = get_github_token(&env) else {
                return Response::error("missing GITHUB_GQL_TOKEN", 500);
            };
            let webhook_secret = get_env_str(&env, "WEBHOOK_SECRET_TOKEN").unwrap_or_default();
            let secrets = [
                bot_token.as_str(),
                gh_token.as_str(),
                expected.as_str(),
                webhook_secret.as_str(),
            ];

            let db = env.d1("DB")?;
            let store = D1Store::new(&db);
            let github = WorkerGitHubClient::new(gh_token.clone());
            let telegram = WorkerTelegramClient::new(bot_token.clone());
            let now_ms = worker::Date::now().as_millis();
            let now_ts = (now_ms / 1000) as i64;
            let lease_owner = make_lease_owner("http", now_ms, path.len());

            return match run_sync_cycle(
                &store,
                &github,
                &telegram,
                load_sync_config(&env),
                now_ts,
                &lease_owner,
            )
            .await
            {
                Ok(report) if report.errors.is_empty() => {
                    log_info(
                        "update_repos_ok",
                        serde_json::json!({
                            "repos_checked": report.repos_checked,
                            "repos_removed": report.repos_removed,
                            "jobs_created": report.jobs_created,
                            "notifications_sent": report.notifications_sent,
                            "chats_purged": report.chats_purged,
                        }),
                    );
                    Response::ok(REPOS_UPDATED_OK)
                }
                Ok(report) => {
                    let scrubbed: Vec<String> = report
                        .errors
                        .iter()
                        .map(|e| redact_secrets(e, &secrets))
                        .collect();
                    log_error("update_repos_partial", &format!("{scrubbed:?}"));
                    Response::from_json(&scrubbed)
                }
                Err(err) => {
                    let scrubbed = redact_secrets(&err.to_string(), &secrets);
                    log_error("update_repos_err", &scrubbed);
                    Response::from_json(&vec![scrubbed])
                }
            };
        }

        if method == worker::Method::Post && path == "/setup-webhook" {
            let expected =
                match read_and_verify_admin_token(&mut req, &env, "setup_webhook_auth", 401).await?
                {
                    AdminAuth::Ok(secret) => secret,
                    AdminAuth::Reject(resp) => return Ok(resp),
                };

            let Some(bot_token) = get_env_str(&env, "TELEGRAM_BOT_TOKEN") else {
                return Response::error("missing TELEGRAM_BOT_TOKEN", 500);
            };
            let webhook_secret =
                get_env_str(&env, "WEBHOOK_SECRET_TOKEN").filter(|s| !s.is_empty());
            let origin = url.origin().ascii_serialization();
            let token_in_url = webhook_secret.is_none();
            let (webhook_url, redacted_url) = if token_in_url {
                (
                    format!("{origin}/bot/{bot_token}"),
                    format!("{origin}/bot/[REDACTED]"),
                )
            } else {
                let clean = format!("{origin}/webhook");
                (clean.clone(), clean)
            };

            let secrets = [
                bot_token.as_str(),
                expected.as_str(),
                webhook_secret.as_deref().unwrap_or(""),
            ];

            let telegram = WorkerTelegramClient::new(bot_token.clone());
            let params = SetWebhookParams {
                url: webhook_url,
                secret_token: webhook_secret.clone(),
                allowed_updates: vec!["message".to_owned(), "callback_query".to_owned()],
                drop_pending_updates: false,
            };

            return match telegram.set_webhook(&params).await {
                Ok(()) => {
                    log_info(
                        "webhook_configured",
                        serde_json::json!({
                            "url": redacted_url,
                            "token_in_url": token_in_url,
                        }),
                    );
                    Response::from_json(&serde_json::json!({
                        "ok": true,
                        "webhook_url": redacted_url,
                        "secret_header_enabled": params.secret_token.is_some(),
                        "token_in_url": token_in_url,
                    }))
                }
                Err(err) => {
                    let scrubbed = redact_secrets(&err.to_string(), &secrets);
                    log_error("webhook_setup_failed", &scrubbed);
                    Response::from_json(&serde_json::json!({
                        "ok": false,
                        "error": scrubbed,
                    }))
                }
            };
        }

        Response::error("not found", 404)
    }

    #[event(scheduled)]
    pub async fn scheduled(_event: ScheduledEvent, env: Env, _ctx: ScheduleContext) {
        let Some(bot_token) = get_env_str(&env, "TELEGRAM_BOT_TOKEN") else {
            log_error("scheduled", "missing TELEGRAM_BOT_TOKEN");
            return;
        };
        let Some(gh_token) = get_github_token(&env) else {
            log_error("scheduled", "missing GITHUB_GQL_TOKEN");
            return;
        };
        let webhook_secret = get_env_str(&env, "WEBHOOK_SECRET_TOKEN").unwrap_or_default();
        let secrets = [
            bot_token.as_str(),
            gh_token.as_str(),
            webhook_secret.as_str(),
        ];

        let db = match env.d1("DB") {
            Ok(db) => db,
            Err(err) => {
                log_error("scheduled_db", &redact_secrets(&err.to_string(), &secrets));
                return;
            }
        };

        let store = D1Store::new(&db);
        let github = WorkerGitHubClient::new(gh_token.clone());
        let telegram = WorkerTelegramClient::new(bot_token.clone());
        let now_ms = worker::Date::now().as_millis();
        let now_ts = (now_ms / 1000) as i64;
        let lease_owner = make_lease_owner("cron", now_ms, 0);

        match run_sync_cycle(
            &store,
            &github,
            &telegram,
            load_sync_config(&env),
            now_ts,
            &lease_owner,
        )
        .await
        {
            Ok(report) => log_info(
                "scheduled_sync_complete",
                serde_json::json!({
                    "repos_checked": report.repos_checked,
                    "repos_removed": report.repos_removed,
                    "jobs_created": report.jobs_created,
                    "notifications_sent": report.notifications_sent,
                    "chats_purged": report.chats_purged,
                    "errors_count": report.errors.len(),
                }),
            ),
            Err(err) => log_error(
                "scheduled_sync_failed",
                &redact_secrets(&err.to_string(), &secrets),
            ),
        }
    }
}
