use serde_json::{Value, json};

use super::Service;

const TOOLS: [&str; 3] = ["watch_ox_pr", "unwatch_ox_pr", "list_ox_pr_watches"];

pub(super) fn has_tool(name: &str) -> bool {
    TOOLS.contains(&name)
}

pub(super) fn tools() -> Vec<Value> {
    vec![
        json!({
            "name": "watch_ox_pr",
            "description": "Poll a GitHub pull request from the OX session host using local `gh` (works behind NAT with no webhook ingress) and wake this session when CI checks fail, new reviews or review comments land, merge conflicts (`CONFLICTING`) appear, or the PR is ejected from the merge queue. Deduplicates already-reported events and enforces a bounded wake cap (default 10). Watching is advisory only and never grants push or merge permission.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "pr": {
                        "type": "string",
                        "description": "Optional PR number, `#number`, `owner/repo#number`, or GitHub PR URL. Omit to watch the current checkout branch's pull request."
                    },
                    "repo": {
                        "type": "string",
                        "description": "Optional `owner/repo` override passed to `gh --repo`."
                    },
                    "interval_secs": {
                        "type": "integer",
                        "minimum": 60,
                        "maximum": 300,
                        "description": "Poll interval in seconds (60 to 300, default 90)."
                    },
                    "max_wakes": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 100,
                        "description": "Maximum automatic session wakes before pausing (1 to 100, default 10)."
                    },
                    "reset_wakes": {
                        "type": "boolean",
                        "description": "Reset accumulated wake count and re-arm watching if paused at the wake cap."
                    }
                },
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            }
        }),
        json!({
            "name": "unwatch_ox_pr",
            "description": "Stop watching a GitHub pull request on this OX session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "pr": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Optional PR number to stop watching. Omit to stop the active PR watch on this session."
                    }
                },
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        }),
        json!({
            "name": "list_ox_pr_watches",
            "description": "List active and paused GitHub pull request watches on the OX session host for this session (or across the current project when `project_wide` is true).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_wide": {
                        "type": "boolean",
                        "description": "When true, list PR watches across all sessions in the current project."
                    }
                },
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": true,
                "openWorldHint": false
            }
        }),
    ]
}

fn is_valid_github_repo(raw: &str) -> bool {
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

fn is_valid_pr_selector(raw: &str) -> bool {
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
    trimmed.len() <= 256
        && !trimmed.contains("@{")
        && !trimmed
            .chars()
            .any(|c| matches!(c, '\\' | ':' | '?' | '*' | '[' | '~' | '^'))
}

fn validate_pr_arg(val: &Value) -> Result<String, String> {
    let s = val
        .as_str()
        .ok_or_else(|| "pr must be a string.".to_owned())?
        .trim();
    if !is_valid_pr_selector(s) {
        return Err(
            "Provide a valid pull request number, `#number`, `owner/repo#number`, PR URL, or branch name without leading dashes or `..`."
                .into(),
        );
    }
    Ok(s.to_owned())
}

fn validate_repo_arg(val: &Value) -> Result<String, String> {
    let s = val
        .as_str()
        .ok_or_else(|| "repo must be a string.".to_owned())?
        .trim();
    if !is_valid_github_repo(s) {
        return Err(
            "Provide repo as `owner/repo` using `[A-Za-z0-9_.-]` without leading dashes or `..`."
                .into(),
        );
    }
    Ok(s.to_owned())
}

pub(super) fn build_request(name: &str, args: Option<&Value>) -> Result<Value, String> {
    let map = match args {
        None => serde_json::Map::new(),
        Some(v) if v.is_null() => serde_json::Map::new(),
        Some(v) => v
            .as_object()
            .cloned()
            .ok_or("Provide a JSON object for the PR watch arguments.")?,
    };
    match name {
        "watch_ox_pr" => {
            for key in map.keys() {
                if !matches!(
                    key.as_str(),
                    "pr" | "repo" | "interval_secs" | "max_wakes" | "reset_wakes"
                ) {
                    return Err(format!("Unknown watch_ox_pr argument {key:?}."));
                }
            }
            let mut req = serde_json::Map::new();
            req.insert("action".into(), json!("watch"));
            if let Some(v) = map.get("pr").filter(|v| !v.is_null()) {
                req.insert("pr".into(), json!(validate_pr_arg(v)?));
            }
            if let Some(v) = map.get("repo").filter(|v| !v.is_null()) {
                req.insert("repo".into(), json!(validate_repo_arg(v)?));
            }
            if let Some(v) = map.get("interval_secs").filter(|v| !v.is_null()) {
                let secs = v
                    .as_u64()
                    .filter(|s| (60..=300).contains(s))
                    .ok_or("interval_secs must be an integer between 60 and 300.")?;
                req.insert("interval_secs".into(), json!(secs));
            }
            if let Some(v) = map.get("max_wakes").filter(|v| !v.is_null()) {
                let cap = v
                    .as_u64()
                    .filter(|c| (1..=100).contains(c))
                    .ok_or("max_wakes must be an integer between 1 and 100.")?;
                req.insert("max_wakes".into(), json!(cap));
            }
            if let Some(v) = map.get("reset_wakes").filter(|v| !v.is_null()) {
                let reset = v.as_bool().ok_or("reset_wakes must be a boolean.")?;
                if reset {
                    req.insert("reset_wakes".into(), json!(true));
                }
            }
            Ok(Value::Object(req))
        }
        "unwatch_ox_pr" => {
            for key in map.keys() {
                if key != "pr" {
                    return Err(format!("Unknown unwatch_ox_pr argument {key:?}."));
                }
            }
            let mut req = serde_json::Map::new();
            req.insert("action".into(), json!("unwatch"));
            if let Some(v) = map.get("pr").filter(|v| !v.is_null()) {
                let pr = v
                    .as_u64()
                    .filter(|&n| n > 0)
                    .ok_or("pr must be a positive pull request number.")?;
                req.insert("pr".into(), json!(pr));
            }
            Ok(Value::Object(req))
        }
        "list_ox_pr_watches" => {
            for key in map.keys() {
                if key != "project_wide" {
                    return Err(format!("Unknown list_ox_pr_watches argument {key:?}."));
                }
            }
            let mut req = serde_json::Map::new();
            req.insert("action".into(), json!("list"));
            if let Some(v) = map.get("project_wide").filter(|v| !v.is_null()) {
                let wide = v.as_bool().ok_or("project_wide must be a boolean.")?;
                if wide {
                    req.insert("project_wide".into(), json!(true));
                }
            }
            Ok(Value::Object(req))
        }
        _ => Err("Unknown PR watch tool.".into()),
    }
}

impl Service {
    pub(super) async fn pr_watch_call(
        &self,
        name: &str,
        args: Option<&Value>,
        thread: Option<&str>,
    ) -> Result<Value, String> {
        let request = build_request(name, args)?;
        let secrets = self.worker_secrets().await.unwrap_or_default();
        let request = super::redact_value(request, &secrets);
        self.host_call_with_policy(
            json!({"op": "pr_watch", "request": request}),
            thread,
            crate::provider::WorkersHost::Auto,
            "Pull request watching needs a running OX session host. Run `ox host install`.",
        )
        .await
    }
}
