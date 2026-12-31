//! Host-polled GitHub pull request watcher models shared by host, gateway, and UI surfaces.
use serde::{Deserialize, Serialize};

/// Negotiated wire capability advertised in `Server::Hello` and `Client::Capabilities`.
pub const CAPABILITY: &str = "pr_watch";

pub const DEFAULT_INTERVAL_SECS: u64 = 90;
pub const MIN_INTERVAL_SECS: u64 = 60;
pub const MAX_INTERVAL_SECS: u64 = 300;

pub const DEFAULT_MAX_WAKES: u32 = 10;
pub const MAX_WAKE_CAP: u32 = 100;

/// Parameters for starting or updating a pull request watch on a hosted session.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PrWatchSpec {
    /// PR number, `#number`, `owner/repo#number`, or GitHub PR URL.
    /// `None` resolves the active checkout branch's pull request via `gh pr view`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<String>,
    /// Optional `owner/repo` override passed to `gh --repo`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Poll interval in seconds (`60..=300`, default `90`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
    /// Maximum automatic session wakes before pausing (`1..=100`, default `10`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_wakes: Option<u32>,
    /// Reset the accumulated wake count and re-arm watching if paused at the cap.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reset_wakes: bool,
}

/// Validate a strict `owner/repo` slug (`^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$`),
/// forbidding leading `-`, `.` or `..` segments, `..` traversal, and extra slashes.
pub fn is_valid_github_repo(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || trimmed.contains("..") {
        return false;
    }
    let Some((owner, repo)) = trimmed.split_once('/') else {
        return false;
    };
    let valid_part = |part: &str| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && !part.starts_with('-')
            && !part.contains('/')
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    };
    valid_part(owner) && valid_part(repo)
}

/// Validate a pull request selector (`123`, `#123`, `owner/repo#123`, PR URL, or safe Git branch name),
/// forbidding leading `-`, `..`, `0` PR numbers, whitespace, and control characters.
pub fn is_valid_pr_selector(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed.starts_with('-')
        || trimmed.contains("..")
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    if let Some(num) = trimmed.strip_prefix('#') {
        return num.parse::<u64>().is_ok_and(|n| n > 0);
    }
    if let Some(after_scheme) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    {
        let path_part = after_scheme
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .trim_end_matches('/');
        let parts: Vec<&str> = path_part.split('/').collect();
        // `<host>/<owner>/<repo>/pull/<number>`
        if parts.len() != 5 || parts[0].is_empty() || parts[3] != "pull" {
            return false;
        }
        let repo_slug = format!("{}/{}", parts[1], parts[2]);
        return is_valid_github_repo(&repo_slug) && parts[4].parse::<u64>().is_ok_and(|n| n > 0);
    }
    if let Some((repo_part, num_part)) = trimmed.split_once('#') {
        return is_valid_github_repo(repo_part) && num_part.parse::<u64>().is_ok_and(|n| n > 0);
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return trimmed.parse::<u64>().is_ok_and(|n| n > 0);
    }
    // Safe Git branch name
    trimmed.len() <= 256
        && !trimmed.contains("@{")
        && !trimmed
            .chars()
            .any(|c| matches!(c, '\\' | ':' | '?' | '*' | '[' | '~' | '^'))
}

impl PrWatchSpec {
    pub fn is_valid(&self) -> bool {
        self.pr.as_deref().is_none_or(is_valid_pr_selector)
            && self.repo.as_deref().is_none_or(is_valid_github_repo)
            && self
                .interval_secs
                .is_none_or(|secs| (MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS).contains(&secs))
            && self
                .max_wakes
                .is_none_or(|cap| (1..=MAX_WAKE_CAP).contains(&cap))
    }

    pub fn normalized_interval(&self) -> u64 {
        self.interval_secs
            .unwrap_or(DEFAULT_INTERVAL_SECS)
            .clamp(MIN_INTERVAL_SECS, MAX_INTERVAL_SECS)
    }

    pub fn normalized_max_wakes(&self) -> u32 {
        self.max_wakes
            .unwrap_or(DEFAULT_MAX_WAKES)
            .clamp(1, MAX_WAKE_CAP)
    }
}

/// One failing CI check reported by `gh pr view`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PrFailedCheck {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub conclusion: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Projected pull request watch state attached to a session (`detail["pr_watch"]`).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PrWatchView {
    pub number: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub repo: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// `"OPEN"`, `"DRAFT"`, `"MERGED"`, or `"CLOSED"`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mergeable: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_state_status: Option<String>,
    #[serde(default)]
    pub checks_total: u32,
    #[serde(default)]
    pub checks_passed: u32,
    #[serde(default)]
    pub checks_failed: u32,
    #[serde(default)]
    pub checks_pending: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_checks: Vec<PrFailedCheck>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_decision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_review_summary: Option<String>,
    #[serde(default)]
    pub watching: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_reason: Option<String>,
    #[serde(default)]
    pub wake_count: u32,
    #[serde(default)]
    pub max_wakes: u32,
    #[serde(default)]
    pub interval_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checked_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl PrWatchView {
    pub fn has_conflict(&self) -> bool {
        self.mergeable.as_deref() == Some("CONFLICTING")
            || self.merge_state_status.as_deref() == Some("DIRTY")
    }

    pub fn status_badge(&self) -> &'static str {
        if self.state == "MERGED" {
            "MERGED"
        } else if self.state == "CLOSED" {
            "CLOSED"
        } else if self.checks_failed > 0 {
            "CHECKS FAILED"
        } else if self.has_conflict() {
            "CONFLICT"
        } else if !self.watching {
            "PAUSED"
        } else {
            "WATCHING"
        }
    }

    /// Compact single-line summary for Desktop and Mobile OX Arcade headers, e.g.:
    /// `#812 · 12/14 checks · Watching`
    pub fn summary_line(&self) -> String {
        let checks = if self.checks_total == 0 {
            "no checks".to_owned()
        } else if self.checks_failed > 0 {
            format!(
                "{}/{} checks ({} failed)",
                self.checks_passed, self.checks_total, self.checks_failed
            )
        } else {
            format!("{}/{} checks", self.checks_passed, self.checks_total)
        };
        let state_part = if self.has_conflict() {
            "Conflict".to_owned()
        } else if let Some(reason) = &self.paused_reason {
            reason.clone()
        } else if self.watching {
            if self.max_wakes > 0 && self.wake_count > 0 {
                format!("Watching ({}/{})", self.wake_count, self.max_wakes)
            } else {
                "Watching".to_owned()
            }
        } else if !self.state.is_empty() {
            self.state.clone()
        } else {
            "Paused".to_owned()
        };
        format!("#{} · {checks} · {state_part}", self.number)
    }
}

/// Gateway MCP operations routed via `ParentCall::PrWatch`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PrWatchCall {
    Watch {
        #[serde(flatten)]
        spec: PrWatchSpec,
    },
    Unwatch {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pr: Option<u64>,
    },
    List {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        project_wide: bool,
    },
}
