//! GitHub GraphQL v4 client, parameterized batch query builder, and response parser.

use std::collections::HashMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::domain::{RepoDbId, RepoSlug, canonical_github_repo_url, is_valid_github_repo_url};
use crate::error::AppError;

/// Snapshot of a published GitHub release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseSnapshot {
    /// GitHub GraphQL node ID for the release.
    pub id: String,
    /// Release tag name (e.g., `v1.2.3`).
    pub tag_name: String,
    /// Whether this release is marked as a prerelease.
    pub is_prerelease: bool,
}

/// Canonical repository metadata returned from GitHub GraphQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubRepoInfo {
    /// GitHub GraphQL node ID for the repository.
    pub github_id: String,
    /// Canonical owner login.
    pub owner: String,
    /// Canonical repository name.
    pub name: String,
    /// Canonical HTML repository URL (`https://github.com/owner/repo`).
    pub url: String,
    /// Latest published non-prerelease release (`repository.latestRelease`).
    pub stable_release: Option<ReleaseSnapshot>,
    /// Newest published non-draft release (stable or prerelease).
    pub latest_release: Option<ReleaseSnapshot>,
}

/// Target repository for an aliased batch GraphQL poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoPollTarget {
    /// Internal D1 surrogate ID.
    pub db_id: RepoDbId,
    /// Repository owner login.
    pub owner: String,
    /// Repository name.
    pub name: String,
}

/// Per-repository result from a GitHub GraphQL lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoCheckOutcome {
    /// Repository exists, is public, and was resolved cleanly.
    Resolved(GitHubRepoInfo),
    /// GitHub definitively reported the repository does not exist or is non-public.
    NotFound,
    /// Transient failure (rate limit, 5xx, partial/nested error); do not delete subscriptions.
    TransientError(String),
}

/// Parameterized GraphQL POST payload using variables to prevent query injection.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GraphQlRequest {
    /// Parameterized GraphQL query document.
    pub query: String,
    /// Typed variable bindings for all repository owners and names.
    pub variables: serde_json::Map<String, Value>,
}

/// Builds a single parameterized aliased GraphQL request covering all repositories in `targets`.
#[must_use]
pub fn build_batch_repos_request(targets: &[RepoPollTarget]) -> GraphQlRequest {
    let mut decls = String::with_capacity(targets.len().saturating_mul(24));
    let mut fields = String::with_capacity(targets.len().saturating_mul(230));
    let mut variables = serde_json::Map::with_capacity(targets.len().saturating_mul(2));

    for (idx, target) in targets.iter().enumerate() {
        if idx > 0 {
            decls.push(',');
        }
        let _ = write!(&mut decls, "$o{idx}:String!,$n{idx}:String!");
        let _ = write!(
            &mut fields,
            "r{idx}:repository(owner:$o{idx},name:$n{idx}){{id url name isPrivate visibility owner{{login}}latestRelease{{id tagName}}releases(first:2,orderBy:{{field:CREATED_AT,direction:DESC}}){{nodes{{id tagName isPrerelease isDraft}}}}}}"
        );
        variables.insert(format!("o{idx}"), Value::String(target.owner.clone()));
        variables.insert(format!("n{idx}"), Value::String(target.name.clone()));
    }

    let mut query = String::with_capacity(decls.len() + fields.len() + 12);
    query.push_str("query(");
    query.push_str(&decls);
    query.push_str("){");
    query.push_str(&fields);
    query.push('}');

    GraphQlRequest { query, variables }
}

#[derive(Debug, Deserialize)]
struct GraphQlEnvelope {
    data: Option<serde_json::Map<String, Value>>,
    errors: Option<Vec<GraphQlError>>,
}

#[derive(Debug, Deserialize)]
struct GraphQlError {
    #[serde(rename = "type")]
    error_type: Option<String>,
    #[serde(default)]
    message: String,
    path: Option<Vec<Value>>,
}

#[derive(Debug, Deserialize)]
struct RawRepository {
    id: String,
    url: String,
    name: String,
    #[serde(rename = "isPrivate")]
    is_private: bool,
    #[serde(default)]
    visibility: Option<String>,
    owner: RawOwner,
    #[serde(rename = "latestRelease")]
    latest_release: Option<RawLatestRelease>,
    releases: RawReleasesConnection,
}

#[derive(Debug, Deserialize)]
struct RawOwner {
    login: String,
}

#[derive(Debug, Deserialize)]
struct RawLatestRelease {
    id: String,
    #[serde(rename = "tagName")]
    tag_name: String,
}

#[derive(Debug, Deserialize)]
struct RawReleasesConnection {
    #[serde(default)]
    nodes: Vec<RawReleaseNode>,
}

#[derive(Debug, Deserialize)]
struct RawReleaseNode {
    id: String,
    #[serde(rename = "tagName")]
    tag_name: String,
    #[serde(rename = "isPrerelease")]
    is_prerelease: bool,
    #[serde(rename = "isDraft", default)]
    is_draft: bool,
}

/// Parses a GitHub GraphQL batch response into per-repository outcomes.
///
/// Rejects private/non-public repositories as [`RepoCheckOutcome::NotFound`],
/// validates upstream slugs and canonical `https://github.com/{owner}/{name}` URLs,
/// and only treats top-level, unambiguous `NOT_FOUND` errors as deletions.
pub fn parse_batch_repos_response(
    body: &str,
    targets: &[RepoPollTarget],
) -> Result<Vec<(RepoDbId, RepoCheckOutcome)>, AppError> {
    let envelope: GraphQlEnvelope = serde_json::from_str(body)?;

    let mut alias_errors: HashMap<&str, Vec<&GraphQlError>> = HashMap::new();
    let mut global_error: Option<&str> = None;

    if let Some(errors) = envelope.errors.as_deref() {
        for err in errors {
            if let Some(alias) = err
                .path
                .as_deref()
                .and_then(|path| path.first())
                .and_then(Value::as_str)
            {
                alias_errors.entry(alias).or_default().push(err);
            } else if global_error.is_none() {
                global_error = Some(err.message.as_str());
            }
        }
    }

    let Some(data) = envelope.data else {
        let msg = global_error
            .unwrap_or("github graphql response missing data")
            .to_owned();
        return Err(AppError::GitHubApi(msg));
    };

    let mut results = Vec::with_capacity(targets.len());
    let mut alias = String::with_capacity(8);

    for (idx, target) in targets.iter().enumerate() {
        alias.clear();
        let _ = write!(&mut alias, "r{idx}");

        let outcome = match data.get(alias.as_str()) {
            Some(Value::Object(obj)) => {
                match serde_json::from_value::<RawRepository>(Value::Object(obj.clone())) {
                    Ok(raw) => {
                        if raw.is_private
                            || raw
                                .visibility
                                .as_deref()
                                .is_some_and(|v| !v.eq_ignore_ascii_case("PUBLIC"))
                        {
                            RepoCheckOutcome::NotFound
                        } else if let Some(canonical_url) =
                            canonical_github_repo_url(&raw.owner.login, &raw.name)
                        {
                            let raw_url_trimmed = raw.url.trim_end_matches('/');
                            if !is_valid_github_repo_url(raw_url_trimmed)
                                || !raw_url_trimmed.eq_ignore_ascii_case(&canonical_url)
                            {
                                RepoCheckOutcome::TransientError(
                                    "invalid upstream repository url".to_owned(),
                                )
                            } else {
                                let stable_release =
                                    raw.latest_release.map(|rel| ReleaseSnapshot {
                                        id: rel.id,
                                        tag_name: rel.tag_name,
                                        is_prerelease: false,
                                    });
                                let latest_release = raw
                                    .releases
                                    .nodes
                                    .into_iter()
                                    .find(|node| !node.is_draft)
                                    .map(|node| ReleaseSnapshot {
                                        id: node.id,
                                        tag_name: node.tag_name,
                                        is_prerelease: node.is_prerelease,
                                    });
                                RepoCheckOutcome::Resolved(GitHubRepoInfo {
                                    github_id: raw.id,
                                    owner: raw.owner.login,
                                    name: raw.name,
                                    url: canonical_url,
                                    stable_release,
                                    latest_release,
                                })
                            }
                        } else {
                            RepoCheckOutcome::TransientError(
                                "invalid upstream repository slug".to_owned(),
                            )
                        }
                    }
                    Err(err) => {
                        RepoCheckOutcome::TransientError(format!("invalid repo payload: {err}"))
                    }
                }
            }
            Some(Value::Null) | None => {
                if let Some(errs) = alias_errors.get(alias.as_str()) {
                    if is_definitive_repo_not_found(alias.as_str(), errs) {
                        RepoCheckOutcome::NotFound
                    } else {
                        let msg = errs.first().map_or_else(String::new, |e| e.message.clone());
                        RepoCheckOutcome::TransientError(msg)
                    }
                } else {
                    RepoCheckOutcome::TransientError(
                        global_error
                            .unwrap_or("repository alias missing from response")
                            .to_owned(),
                    )
                }
            }
            Some(_) => RepoCheckOutcome::TransientError("unexpected alias value type".to_owned()),
        };

        results.push((target.db_id, outcome));
    }

    Ok(results)
}

fn is_single_alias_not_found(alias: &str, err: &GraphQlError) -> bool {
    let matches_exact_path = matches!(
        err.path.as_deref(),
        Some([Value::String(path_alias)]) if path_alias == alias
    );
    if !matches_exact_path {
        return false;
    }

    match err.error_type.as_deref() {
        Some("NOT_FOUND") => true,
        Some(_) => false,
        None => err
            .message
            .contains("Could not resolve to a Repository with the name"),
    }
}

fn is_definitive_repo_not_found(alias: &str, errors: &[&GraphQlError]) -> bool {
    !errors.is_empty()
        && errors
            .iter()
            .all(|err| is_single_alias_not_found(alias, err))
}

#[cfg(target_arch = "wasm32")]
fn truncate_utf8_preview(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Abstract GitHub GraphQL gateway for testability.
///
/// Intentionally omits `+ Send` bounds because Cloudflare Workers Wasm futures are `!Send`.
#[cfg_attr(
    not(any(target_arch = "wasm32", test)),
    expect(dead_code, reason = "used by wasm32 entrypoint and native tests")
)]
pub(crate) trait GitHubGateway {
    async fn fetch_repo(&self, slug: &RepoSlug) -> Result<RepoCheckOutcome, AppError>;
    async fn fetch_repos_batch(
        &self,
        targets: &[RepoPollTarget],
    ) -> Result<Vec<(RepoDbId, RepoCheckOutcome)>, AppError>;
}

/// Production Cloudflare Workers GitHub GraphQL client.
#[cfg(target_arch = "wasm32")]
pub struct WorkerGitHubClient {
    token: String,
}

#[cfg(target_arch = "wasm32")]
impl WorkerGitHubClient {
    /// Creates a new GitHub GraphQL client authenticated with a bearer token.
    #[must_use]
    pub fn new(token: String) -> Self {
        Self { token }
    }

    fn scrub_err(&self, message: &str) -> AppError {
        AppError::GitHubApi(crate::security::redact_secrets(
            message,
            &[self.token.as_str()],
        ))
    }
}

#[cfg(target_arch = "wasm32")]
impl GitHubGateway for WorkerGitHubClient {
    async fn fetch_repo(&self, slug: &RepoSlug) -> Result<RepoCheckOutcome, AppError> {
        let targets = [RepoPollTarget {
            db_id: RepoDbId(0),
            owner: slug.owner.clone(),
            name: slug.name.clone(),
        }];
        let mut results = self.fetch_repos_batch(&targets).await?;
        results
            .pop()
            .map(|(_, outcome)| outcome)
            .ok_or_else(|| AppError::GitHubApi("empty response for single repo lookup".to_owned()))
    }

    async fn fetch_repos_batch(
        &self,
        targets: &[RepoPollTarget],
    ) -> Result<Vec<(RepoDbId, RepoCheckOutcome)>, AppError> {
        if targets.is_empty() {
            return Ok(Vec::new());
        }

        let gql_request = build_batch_repos_request(targets);
        let payload = serde_json::to_string(&gql_request)?;

        let headers = worker::Headers::new();
        headers
            .set("Authorization", &format!("Bearer {}", self.token))
            .map_err(|err| self.scrub_err(&err.to_string()))?;
        headers
            .set("Content-Type", "application/json")
            .map_err(|err| self.scrub_err(&err.to_string()))?;
        headers
            .set("User-Agent", "github-release-bot-rust/0.1.0")
            .map_err(|err| self.scrub_err(&err.to_string()))?;

        let mut init = worker::RequestInit::new();
        init.with_method(worker::Method::Post)
            .with_headers(headers)
            .with_body(Some(payload.into()));

        let request = worker::Request::new_with_init("https://api.github.com/graphql", &init)
            .map_err(|err| self.scrub_err(&err.to_string()))?;
        let mut response = worker::Fetch::Request(request)
            .send()
            .await
            .map_err(|err| self.scrub_err(&err.to_string()))?;
        let status = response.status_code();
        let body = response
            .text()
            .await
            .map_err(|err| self.scrub_err(&err.to_string()))?;

        if !(200..300).contains(&status) {
            let preview = truncate_utf8_preview(&body, 512);
            return Err(self.scrub_err(&format!("HTTP {status}: {preview}")));
        }

        parse_batch_repos_response(&body, targets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_parameterized_batch_request_with_variables() {
        let targets = [
            RepoPollTarget {
                db_id: RepoDbId(10),
                owner: "rust-lang".to_owned(),
                name: "rust".to_owned(),
            },
            RepoPollTarget {
                db_id: RepoDbId(20),
                owner: "bad\"}\n{viewer{login}}".to_owned(),
                name: "workers\\rs".to_owned(),
            },
        ];

        let req = build_batch_repos_request(&targets);
        assert!(req.query.starts_with("query($o0:String!,$n0:String!,"));
        assert!(req.query.contains("r0:repository(owner:$o0,name:$n0)"));
        assert!(req.query.contains("r1:repository(owner:$o1,name:$n1)"));
        assert!(req.query.contains("isPrivate visibility"));
        assert!(
            req.query
                .contains("orderBy:{field:CREATED_AT,direction:DESC}")
        );
        assert!(req.query.contains("isDraft"));
        assert!(!req.query.contains("viewer"));
        assert_eq!(
            req.variables.get("o1"),
            Some(&Value::String("bad\"}\n{viewer{login}}".to_owned()))
        );
        assert_eq!(
            req.variables.get("n1"),
            Some(&Value::String("workers\\rs".to_owned()))
        );
    }

    #[test]
    fn parses_resolved_private_internal_not_found_and_transient_errors() {
        let targets = [
            RepoPollTarget {
                db_id: RepoDbId(1),
                owner: "rust-lang".to_owned(),
                name: "rust".to_owned(),
            },
            RepoPollTarget {
                db_id: RepoDbId(2),
                owner: "ghost".to_owned(),
                name: "deleted".to_owned(),
            },
            RepoPollTarget {
                db_id: RepoDbId(3),
                owner: "flaky".to_owned(),
                name: "repo".to_owned(),
            },
            RepoPollTarget {
                db_id: RepoDbId(4),
                owner: "org".to_owned(),
                name: "secret".to_owned(),
            },
            RepoPollTarget {
                db_id: RepoDbId(5),
                owner: "org".to_owned(),
                name: "internal".to_owned(),
            },
            RepoPollTarget {
                db_id: RepoDbId(6),
                owner: "org".to_owned(),
                name: "nested".to_owned(),
            },
            RepoPollTarget {
                db_id: RepoDbId(7),
                owner: "org".to_owned(),
                name: "phrase".to_owned(),
            },
        ];

        let response = r#"{
            "data": {
                "r0": {
                    "id": "R_123",
                    "url": "https://github.com/rust-lang/rust",
                    "name": "rust",
                    "isPrivate": false,
                    "visibility": "PUBLIC",
                    "owner": { "login": "rust-lang" },
                    "latestRelease": { "id": "RE_STABLE", "tagName": "1.100.0" },
                    "releases": {
                        "nodes": [
                            { "id": "RE_DRAFT", "tagName": "1.101.0-draft", "isPrerelease": false, "isDraft": true },
                            { "id": "RE_PRE", "tagName": "1.101.0-beta.1", "isPrerelease": true, "isDraft": false }
                        ]
                    }
                },
                "r1": null,
                "r2": null,
                "r3": {
                    "id": "R_PRIV",
                    "url": "https://github.com/org/secret",
                    "name": "secret",
                    "isPrivate": true,
                    "visibility": "PRIVATE",
                    "owner": { "login": "org" },
                    "latestRelease": null,
                    "releases": { "nodes": [] }
                },
                "r4": {
                    "id": "R_INT",
                    "url": "https://github.com/org/internal",
                    "name": "internal",
                    "isPrivate": false,
                    "visibility": "INTERNAL",
                    "owner": { "login": "org" },
                    "latestRelease": null,
                    "releases": { "nodes": [] }
                },
                "r5": null,
                "r6": null
            },
            "errors": [
                {
                    "type": "NOT_FOUND",
                    "path": ["r1"],
                    "message": "Could not resolve to a Repository with the name 'ghost/deleted'."
                },
                {
                    "type": "SERVICE_UNAVAILABLE",
                    "path": ["r2"],
                    "message": "Something went wrong while executing your query."
                },
                {
                    "type": "NOT_FOUND",
                    "path": ["r5", "releases"],
                    "message": "Nested release not found."
                },
                {
                    "type": "INTERNAL",
                    "path": ["r6"],
                    "message": "Could not resolve to a Repository with the name 'org/phrase'."
                }
            ]
        }"#;

        let parsed = parse_batch_repos_response(response, &targets);
        assert!(parsed.is_ok());
        let Ok(outcomes) = parsed else {
            return;
        };

        assert_eq!(outcomes.len(), 7);
        assert_eq!(
            outcomes[0],
            (
                RepoDbId(1),
                RepoCheckOutcome::Resolved(GitHubRepoInfo {
                    github_id: "R_123".to_owned(),
                    owner: "rust-lang".to_owned(),
                    name: "rust".to_owned(),
                    url: "https://github.com/rust-lang/rust".to_owned(),
                    stable_release: Some(ReleaseSnapshot {
                        id: "RE_STABLE".to_owned(),
                        tag_name: "1.100.0".to_owned(),
                        is_prerelease: false,
                    }),
                    latest_release: Some(ReleaseSnapshot {
                        id: "RE_PRE".to_owned(),
                        tag_name: "1.101.0-beta.1".to_owned(),
                        is_prerelease: true,
                    }),
                })
            )
        );
        assert_eq!(outcomes[1], (RepoDbId(2), RepoCheckOutcome::NotFound));
        assert!(matches!(outcomes[2].1, RepoCheckOutcome::TransientError(_)));
        assert_eq!(outcomes[3], (RepoDbId(4), RepoCheckOutcome::NotFound));
        assert_eq!(outcomes[4], (RepoDbId(5), RepoCheckOutcome::NotFound));
        assert!(matches!(outcomes[5].1, RepoCheckOutcome::TransientError(_)));
        assert!(matches!(outcomes[6].1, RepoCheckOutcome::TransientError(_)));
    }

    #[test]
    fn rejects_invalid_upstream_slug_and_external_url() {
        let targets = [
            RepoPollTarget {
                db_id: RepoDbId(1),
                owner: "org".to_owned(),
                name: "one".to_owned(),
            },
            RepoPollTarget {
                db_id: RepoDbId(2),
                owner: "org".to_owned(),
                name: "two".to_owned(),
            },
        ];

        let response = r#"{
            "data": {
                "r0": {
                    "id": "R_BAD_SLUG",
                    "url": "https://github.com/org/one",
                    "name": "bad\"name",
                    "isPrivate": false,
                    "visibility": "PUBLIC",
                    "owner": { "login": "org" },
                    "latestRelease": null,
                    "releases": { "nodes": [] }
                },
                "r1": {
                    "id": "R_BAD_URL",
                    "url": "https://evil.example/org/two",
                    "name": "two",
                    "isPrivate": false,
                    "visibility": "PUBLIC",
                    "owner": { "login": "org" },
                    "latestRelease": null,
                    "releases": { "nodes": [] }
                }
            }
        }"#;

        let parsed = parse_batch_repos_response(response, &targets);
        assert!(parsed.is_ok());
        let Ok(outcomes) = parsed else {
            return;
        };
        assert!(matches!(outcomes[0].1, RepoCheckOutcome::TransientError(_)));
        assert!(matches!(outcomes[1].1, RepoCheckOutcome::TransientError(_)));
    }

    #[test]
    fn coexisting_transient_error_blocks_not_found_purge() {
        let targets = [RepoPollTarget {
            db_id: RepoDbId(1),
            owner: "org".to_owned(),
            name: "repo".to_owned(),
        }];
        let response = r#"{
            "data": { "r0": null },
            "errors": [
                { "type": "NOT_FOUND", "path": ["r0"], "message": "not found" },
                { "type": "SERVICE_UNAVAILABLE", "path": ["r0"], "message": "transient" }
            ]
        }"#;
        let parsed = parse_batch_repos_response(response, &targets);
        assert!(parsed.is_ok());
        let Ok(outcomes) = parsed else {
            return;
        };
        assert!(matches!(outcomes[0].1, RepoCheckOutcome::TransientError(_)));
    }

    #[test]
    fn errors_when_data_field_is_missing() {
        let targets = [RepoPollTarget {
            db_id: RepoDbId(1),
            owner: "a".to_owned(),
            name: "b".to_owned(),
        }];
        let body = r#"{"errors":[{"message":"API rate limit exceeded"}]}"#;
        let err = parse_batch_repos_response(body, &targets);
        assert!(err.is_err());
    }
}
