//! Validated domain types, zero-regex GitHub repository slug parsing, and callback encoding.

use std::fmt::Write as _;

use crate::consts::{
    ADD_CALLBACK, DELETE_OPERATION_PREFIX, FLIP_OPERATION_PREFIX, FORWARD_OPERATION_PREFIX,
    MENU_CALLBACK, PREVIOUS_OPERATION_PREFIX, SEE_ALL_CALLBACK,
};

/// Telegram chat identifier newtype.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChatId(pub i64);

/// Telegram message identifier newtype.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MessageId(pub i64);

/// Internal integer surrogate primary key for a deduplicated repository in D1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RepoDbId(pub i64);

/// Validated GitHub repository `owner/name` slug.
///
/// Only ASCII `[A-Za-z0-9._-]` characters are accepted, making GraphQL string
/// interpolation safe against injection by construction.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepoSlug {
    /// Repository owner login (1..=39 ASCII chars).
    pub owner: String,
    /// Repository name (1..=100 ASCII chars).
    pub name: String,
}

impl RepoSlug {
    /// Parses `owner/repo`, `https://github.com/owner/repo`, `http://github.com/owner/repo`,
    /// `github.com/owner/repo`, or `https://github.com:owner:repo` (with optional trailing `/` or `.git`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }

        let without_scheme = trimmed
            .strip_prefix("https://")
            .or_else(|| trimmed.strip_prefix("http://"))
            .unwrap_or(trimmed);

        let had_scheme = without_scheme.len() != trimmed.len();
        let path = if let Some(rest) = strip_ascii_prefix_ignore_case(without_scheme, "github.com/")
        {
            rest
        } else if let Some(rest) = strip_ascii_prefix_ignore_case(without_scheme, "github.com:") {
            rest
        } else if let Some(rest) = strip_ascii_prefix_ignore_case(without_scheme, "www.github.com/")
        {
            rest
        } else if had_scheme {
            // Reject non-GitHub URLs.
            return None;
        } else {
            without_scheme
        };

        let path = path.trim_end_matches('/');
        let mut parts = path.split(['/', ':']);
        let owner = parts.next()?;
        let repo_raw = parts.next()?;
        if parts.next().is_some() {
            return None;
        }

        let repo = repo_raw
            .strip_suffix(".git")
            .filter(|stripped| !stripped.is_empty())
            .unwrap_or(repo_raw);

        if !Self::is_valid_parts(owner, repo) {
            return None;
        }

        Some(Self {
            owner: owner.to_owned(),
            name: repo.to_owned(),
        })
    }

    /// Validates raw `owner` and `name` parts from an upstream API response.
    #[must_use]
    pub fn from_parts(owner: &str, name: &str) -> Option<Self> {
        if !Self::is_valid_parts(owner, name) {
            return None;
        }
        Some(Self {
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }

    /// Returns `true` when `owner` and `name` conform to safe GitHub slug constraints.
    #[must_use]
    pub fn is_valid_parts(owner: &str, name: &str) -> bool {
        is_valid_owner(owner) && is_valid_repo_name(name)
    }
}

/// Returns the canonical `https://github.com/{owner}/{name}` URL when both segments are valid.
#[must_use]
pub fn canonical_github_repo_url(owner: &str, name: &str) -> Option<String> {
    if !RepoSlug::is_valid_parts(owner, name) {
        return None;
    }
    let mut url = String::with_capacity(19 + owner.len() + 1 + name.len());
    url.push_str("https://github.com/");
    url.push_str(owner);
    url.push('/');
    url.push_str(name);
    Some(url)
}

/// Returns `true` when `url` is strictly `https://github.com/{valid_owner}/{valid_repo}`.
#[must_use]
pub fn is_valid_github_repo_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://github.com/") else {
        return false;
    };
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let Some((owner, name)) = rest.split_once('/') else {
        return false;
    };
    if name.contains('/') {
        return false;
    }
    RepoSlug::is_valid_parts(owner, name)
}

/// Percent-encodes a single URL path segment per RFC 3986 unreserved characters.
///
/// Special-cases `"."` and `".."` so tag names cannot trigger path traversal.
#[must_use]
pub fn percent_encode_path_segment(segment: &str) -> String {
    if segment == "." {
        return "%2E".to_owned();
    }
    if segment == ".." {
        return "%2E%2E".to_owned();
    }

    let mut out = String::with_capacity(segment.len());
    for &b in segment.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'-') {
            out.push(b as char);
        } else {
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

/// Builds a safe GitHub releases URL from a validated repo URL and release tag.
///
/// Falls back to `"https://github.com"` if `repo_url` fails strict origin/path validation.
#[must_use]
pub fn build_github_release_url(repo_url: &str, tag: &str) -> String {
    let base = if is_valid_github_repo_url(repo_url) {
        repo_url.trim_end_matches('/')
    } else {
        "https://github.com"
    };
    if tag.is_empty() {
        let mut out = String::with_capacity(base.len() + 9);
        out.push_str(base);
        out.push_str("/releases");
        out
    } else {
        let encoded = percent_encode_path_segment(tag);
        let mut out = String::with_capacity(base.len() + 14 + encoded.len());
        out.push_str(base);
        out.push_str("/releases/tag/");
        out.push_str(&encoded);
        out
    }
}

/// Parses a comma-separated list of `chat_id`s delivered ahead of a paused cursor.
#[must_use]
pub fn parse_delivered_ahead(raw: &str) -> Vec<i64> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    let mut ids: Vec<i64> = raw
        .split(',')
        .filter_map(|s| s.trim().parse::<i64>().ok())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Encodes `chat_id`s strictly greater than `after_cursor`, sorted and deduplicated.
#[must_use]
pub fn encode_delivered_ahead(ids: &[i64], after_cursor: i64) -> String {
    let mut filtered: Vec<i64> = ids
        .iter()
        .copied()
        .filter(|&id| id > after_cursor)
        .collect();
    if filtered.is_empty() {
        return String::new();
    }
    filtered.sort_unstable();
    filtered.dedup();

    let mut out = String::with_capacity(filtered.len().saturating_mul(12));
    for (idx, id) in filtered.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(&mut out, "{id}");
    }
    out
}

fn strip_ascii_prefix_ignore_case<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    let head = input.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        input.get(prefix.len()..)
    } else {
        None
    }
}

fn is_valid_segment_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
}

fn is_valid_owner(s: &str) -> bool {
    !s.is_empty() && s.len() <= 39 && s != "." && s != ".." && s.bytes().all(is_valid_segment_char)
}

fn is_valid_repo_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 100 && s != "." && s != ".." && s.bytes().all(is_valid_segment_char)
}

/// Typed representation of every Telegram inline keyboard callback payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackAction {
    /// Open the paginated watched repository list at `page` (0-indexed).
    SeeAll { page: usize },
    /// Enter the "Add a repo" flow.
    StartAdd,
    /// Return to the main menu and exit the add-repo state.
    BackToMenu,
    /// Toggle prerelease notifications for `repo_id` and refresh `page` in-place.
    TogglePrerelease {
        repo_id: RepoDbId,
        enable: bool,
        page: usize,
    },
    /// Delete subscription for `repo_id` and refresh `page` in-place.
    DeleteRepo { repo_id: RepoDbId, page: usize },
}

impl CallbackAction {
    /// Decodes a Telegram callback_data payload (supporting both page-preserving
    /// formats and legacy Go `release-bot` formats).
    #[must_use]
    pub fn parse(data: &str) -> Option<Self> {
        match data {
            SEE_ALL_CALLBACK => return Some(Self::SeeAll { page: 0 }),
            ADD_CALLBACK => return Some(Self::StartAdd),
            MENU_CALLBACK => return Some(Self::BackToMenu),
            _ => {}
        }

        if let Some(rest) = data.strip_prefix(PREVIOUS_OPERATION_PREFIX) {
            return rest.parse::<usize>().ok().map(|page| Self::SeeAll { page });
        }

        if let Some(rest) = data.strip_prefix(FORWARD_OPERATION_PREFIX) {
            return rest.parse::<usize>().ok().map(|page| Self::SeeAll { page });
        }

        if let Some(rest) = data.strip_prefix(FLIP_OPERATION_PREFIX) {
            let mut parts = rest.split('_');
            let flag = parts.next()?;
            let enable = match flag {
                "T" => true,
                "F" => false,
                _ => return None,
            };
            let first = parts.next()?;
            return match parts.next() {
                // Page-preserving format: FLOP_{T|F}_{page}_{repo_id}
                Some(repo_id_str) => {
                    if parts.next().is_some() {
                        return None;
                    }
                    let page = first.parse::<usize>().ok()?;
                    let repo_id = repo_id_str.parse::<i64>().ok()?;
                    Some(Self::TogglePrerelease {
                        repo_id: RepoDbId(repo_id),
                        enable,
                        page,
                    })
                }
                // Legacy format: FLOP_{T|F}_{repo_id}
                None => {
                    let repo_id = first.parse::<i64>().ok()?;
                    Some(Self::TogglePrerelease {
                        repo_id: RepoDbId(repo_id),
                        enable,
                        page: 0,
                    })
                }
            };
        }

        if let Some(rest) = data.strip_prefix(DELETE_OPERATION_PREFIX) {
            let mut parts = rest.split('_');
            let page_str = parts.next()?;
            let repo_id_str = parts.next()?;
            if parts.next().is_some() {
                return None;
            }
            let page = page_str.parse::<usize>().ok()?;
            let repo_id = repo_id_str.parse::<i64>().ok()?;
            return Some(Self::DeleteRepo {
                repo_id: RepoDbId(repo_id),
                page,
            });
        }

        // Legacy fallback: raw integer repo ID means delete on page 0.
        data.parse::<i64>().ok().map(|id| Self::DeleteRepo {
            repo_id: RepoDbId(id),
            page: 0,
        })
    }

    /// Encodes the callback action into a compact Telegram `callback_data` string (always <= 64 bytes).
    #[must_use]
    pub fn encode(self) -> String {
        let mut buf = String::with_capacity(24);
        match self {
            Self::SeeAll { page: 0 } => buf.push_str(SEE_ALL_CALLBACK),
            Self::SeeAll { page } => {
                buf.push_str(FORWARD_OPERATION_PREFIX);
                let _ = write!(&mut buf, "{page}");
            }
            Self::StartAdd => buf.push_str(ADD_CALLBACK),
            Self::BackToMenu => buf.push_str(MENU_CALLBACK),
            Self::TogglePrerelease {
                repo_id,
                enable,
                page,
            } => {
                buf.push_str(FLIP_OPERATION_PREFIX);
                buf.push(if enable { 'T' } else { 'F' });
                buf.push('_');
                let _ = write!(&mut buf, "{page}_{}", repo_id.0);
            }
            Self::DeleteRepo { repo_id, page } => {
                buf.push_str(DELETE_OPERATION_PREFIX);
                let _ = write!(&mut buf, "{page}_{}", repo_id.0);
            }
        }
        buf
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consts::MAX_CALLBACK_DATA_BYTES;

    #[test]
    fn repo_slug_parses_all_supported_formats() {
        let expected = Some(RepoSlug {
            owner: "rust-lang".to_owned(),
            name: "rust".to_owned(),
        });
        assert_eq!(RepoSlug::parse("rust-lang/rust"), expected);
        assert_eq!(RepoSlug::parse("  rust-lang/rust  "), expected);
        assert_eq!(
            RepoSlug::parse("https://github.com/rust-lang/rust"),
            expected
        );
        assert_eq!(
            RepoSlug::parse("https://github.com/rust-lang/rust/"),
            expected
        );
        assert_eq!(
            RepoSlug::parse("https://github.com/rust-lang/rust.git"),
            expected
        );
        assert_eq!(
            RepoSlug::parse("http://github.com/rust-lang/rust"),
            expected
        );
        assert_eq!(
            RepoSlug::parse("https://www.github.com/rust-lang/rust"),
            expected
        );
        assert_eq!(RepoSlug::parse("github.com/rust-lang/rust"), expected);
        assert_eq!(RepoSlug::parse("github.com:rust-lang:rust"), expected);
        assert_eq!(
            RepoSlug::parse("https://GitHub.com/rust-lang/rust"),
            expected
        );
        assert_eq!(
            RepoSlug::parse("owner.name/repo_name-1.2"),
            Some(RepoSlug {
                owner: "owner.name".to_owned(),
                name: "repo_name-1.2".to_owned(),
            })
        );
    }

    #[test]
    fn repo_slug_rejects_invalid_and_injection_inputs() {
        assert_eq!(RepoSlug::parse(""), None);
        assert_eq!(RepoSlug::parse("only-one-segment"), None);
        assert_eq!(RepoSlug::parse("https://gitlab.com/owner/repo"), None);
        assert_eq!(
            RepoSlug::parse("https://github.com/owner/repo/releases"),
            None
        );
        assert_eq!(RepoSlug::parse("owner\" { viewer { login } }/repo"), None);
        assert_eq!(RepoSlug::parse("owner/repo\nquery"), None);
        assert_eq!(RepoSlug::parse("../etc"), None);
        assert_eq!(RepoSlug::parse("owner/.."), None);
        assert_eq!(RepoSlug::parse("owner/."), None);
        assert_eq!(RepoSlug::parse("owner/repo space"), None);
        let too_long_owner = format!("{}/repo", "a".repeat(40));
        assert_eq!(RepoSlug::parse(&too_long_owner), None);
        let too_long_repo = format!("owner/{}", "b".repeat(101));
        assert_eq!(RepoSlug::parse(&too_long_repo), None);
    }

    #[test]
    fn callback_action_round_trips_within_telegram_limit() {
        let actions = [
            CallbackAction::SeeAll { page: 0 },
            CallbackAction::SeeAll { page: 42 },
            CallbackAction::StartAdd,
            CallbackAction::BackToMenu,
            CallbackAction::TogglePrerelease {
                repo_id: RepoDbId(i64::MAX),
                enable: true,
                page: 999,
            },
            CallbackAction::TogglePrerelease {
                repo_id: RepoDbId(17),
                enable: false,
                page: 3,
            },
            CallbackAction::DeleteRepo {
                repo_id: RepoDbId(i64::MAX),
                page: 999,
            },
        ];

        for action in actions {
            let encoded = action.encode();
            assert!(
                encoded.len() <= MAX_CALLBACK_DATA_BYTES,
                "callback payload too long: {encoded}"
            );
            assert_eq!(CallbackAction::parse(&encoded), Some(action));
        }
    }

    #[test]
    fn callback_action_parses_legacy_formats() {
        assert_eq!(
            CallbackAction::parse("PRV_2"),
            Some(CallbackAction::SeeAll { page: 2 })
        );
        assert_eq!(
            CallbackAction::parse("FWD_5"),
            Some(CallbackAction::SeeAll { page: 5 })
        );
        assert_eq!(
            CallbackAction::parse("FLOP_T_77"),
            Some(CallbackAction::TogglePrerelease {
                repo_id: RepoDbId(77),
                enable: true,
                page: 0,
            })
        );
        assert_eq!(
            CallbackAction::parse("FLOP_F_77"),
            Some(CallbackAction::TogglePrerelease {
                repo_id: RepoDbId(77),
                enable: false,
                page: 0,
            })
        );
        assert_eq!(
            CallbackAction::parse("99"),
            Some(CallbackAction::DeleteRepo {
                repo_id: RepoDbId(99),
                page: 0,
            })
        );
        assert_eq!(CallbackAction::parse("FLOP_X_1_2"), None);
        assert_eq!(CallbackAction::parse("not-a-callback"), None);
    }

    #[test]
    fn validates_repo_parts_and_canonical_github_urls() {
        assert_eq!(
            RepoSlug::from_parts("rust-lang", "rust"),
            Some(RepoSlug {
                owner: "rust-lang".to_owned(),
                name: "rust".to_owned(),
            })
        );
        assert_eq!(RepoSlug::from_parts("bad\"owner", "rust"), None);
        assert_eq!(RepoSlug::from_parts("owner", "bad/name"), None);
        assert_eq!(
            canonical_github_repo_url("org", "repo"),
            Some("https://github.com/org/repo".to_owned())
        );
        assert_eq!(canonical_github_repo_url("org", ".."), None);

        assert!(is_valid_github_repo_url("https://github.com/org/repo"));
        assert!(is_valid_github_repo_url("https://github.com/org/repo/"));
        assert!(!is_valid_github_repo_url("http://github.com/org/repo"));
        assert!(!is_valid_github_repo_url("https://evil.example/org/repo"));
        assert!(!is_valid_github_repo_url(
            "https://github.com/org/repo/extra"
        ));
        assert!(!is_valid_github_repo_url("https://github.com/org/repo?x=1"));
        assert!(!is_valid_github_repo_url("https://github.com/org/repo#f"));
    }

    #[test]
    fn percent_encodes_path_segments_and_builds_release_urls() {
        assert_eq!(percent_encode_path_segment("."), "%2E");
        assert_eq!(percent_encode_path_segment(".."), "%2E%2E");
        assert_eq!(
            percent_encode_path_segment("v1.2.3-rc_1~a"),
            "v1.2.3-rc_1~a"
        );
        assert_eq!(
            percent_encode_path_segment("v1.0#frag?x=1&y=2"),
            "v1.0%23frag%3Fx%3D1%26y%3D2"
        );
        assert_eq!(
            percent_encode_path_segment("a/b c%20é"),
            "a%2Fb%20c%2520%C3%A9"
        );

        assert_eq!(
            build_github_release_url("https://github.com/org/repo", ""),
            "https://github.com/org/repo/releases"
        );
        assert_eq!(
            build_github_release_url("https://github.com/org/repo", "v1.0#frag"),
            "https://github.com/org/repo/releases/tag/v1.0%23frag"
        );
        assert_eq!(
            build_github_release_url("https://github.com/org/repo", ".."),
            "https://github.com/org/repo/releases/tag/%2E%2E"
        );
        assert_eq!(
            build_github_release_url("https://evil.example/org/repo", "v1.0"),
            "https://github.com/releases/tag/v1.0"
        );
    }

    #[test]
    fn delivered_ahead_round_trips_sorted_deduped_and_pruned() {
        let encoded = encode_delivered_ahead(&[50, 10, 30, 50, 5], 10);
        assert_eq!(encoded, "30,50");
        assert_eq!(parse_delivered_ahead(&encoded), vec![30, 50]);
        assert_eq!(encode_delivered_ahead(&[1, 2, 3], 5), "");
        assert!(parse_delivered_ahead("").is_empty());
        assert_eq!(parse_delivered_ahead("20,bad,10,20"), vec![10, 20]);
    }
}
