//! Provider-reported thread usage and account limit windows.
pub mod overview;
pub mod probe;
pub mod reported;
use reported::next_sequence;
use reported::{Observation, Reporter, WorkerReport};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenCounts {
    pub total_tokens: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cached_input_tokens: i64,
    pub reasoning_output_tokens: i64,
}
impl TokenCounts {
    pub fn add_assign(&mut self, other: &Self) {
        self.total_tokens = self.total_tokens.saturating_add(other.total_tokens);
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cached_input_tokens = self
            .cached_input_tokens
            .saturating_add(other.cached_input_tokens);
        self.reasoning_output_tokens = self
            .reasoning_output_tokens
            .saturating_add(other.reasoning_output_tokens);
    }
    pub fn sub_assign(&mut self, other: &Self) {
        self.total_tokens = self.total_tokens.saturating_sub(other.total_tokens).max(0);
        self.input_tokens = self.input_tokens.saturating_sub(other.input_tokens).max(0);
        self.output_tokens = self
            .output_tokens
            .saturating_sub(other.output_tokens)
            .max(0);
        self.cached_input_tokens = self
            .cached_input_tokens
            .saturating_sub(other.cached_input_tokens)
            .max(0);
        self.reasoning_output_tokens = self
            .reasoning_output_tokens
            .saturating_sub(other.reasoning_output_tokens)
            .max(0);
    }
}
#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub total: TokenCounts,
    pub last: TokenCounts,
    pub model_context_window: Option<i64>,
}
impl TokenUsage {
    pub fn context_percent(&self) -> Option<f64> {
        self.model_context_window
            .filter(|&n| n > 0)
            .map(|size| 100. * self.last.total_tokens.max(0) as f64 / size as f64)
    }
}
#[derive(Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LimitWindow {
    pub used_percent: i64,
    pub resets_at: Option<i64>,
    pub window_duration_mins: Option<i64>,
}
#[derive(Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub primary: Option<LimitWindow>,
    pub secondary: Option<LimitWindow>,
    pub limit_name: Option<String>,
    pub limit_id: Option<String>,
    /// The plan Codex names on the snapshot, such as `promax`. Older Codex omits it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_type: Option<String>,
}
impl Limits {
    pub fn windows(&self) -> impl Iterator<Item = &LimitWindow> {
        self.primary.iter().chain(self.secondary.iter())
    }
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountLimits {
    pub rate_limits: Limits,
    pub rate_limits_by_limit_id: Option<BTreeMap<String, Limits>>,
    /// Free full resets granted to the account. Older Codex omits it, and a
    /// malformed value loses only the credits, never the limits.
    #[serde(default, deserialize_with = "overview::lenient")]
    pub rate_limit_reset_credits: Option<overview::ResetCreditsSummary>,
}
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Usage {
    pub limits: BTreeMap<String, Limits>,
    pub requested: bool,
    pub loading: bool,
    pub error: Option<String>,
    #[serde(skip)]
    pub worker_report: Option<WorkerReport>,
    #[serde(skip)]
    pub(crate) reporter: Option<Reporter>,
    revision: u64,
    updated: BTreeMap<String, u64>,
}
impl Usage {
    pub(crate) fn codex_account(&mut self, reply: &crate::codex::reply::AccountReply) {
        let next = reply
            .chatgpt()
            .then(|| Reporter::verified(reply.email(), None, self.reporter));
        if next != self.reporter {
            self.requested = false;
            self.limits.clear();
            self.updated.clear();
            self.worker_report = next
                .map(WorkerReport::select)
                .or_else(|| self.reporter.map(WorkerReport::leave));
            self.reporter = next;
        }
    }
    pub(crate) fn version(&self) -> u64 {
        self.revision
    }
    pub(crate) fn update(&mut self, limits: Limits) {
        self.revision += 1;
        self.error = None;
        let key = limits.limit_id.clone().unwrap_or_else(|| "codex".into());
        self.worker_report = self.reporter.map(|id| {
            WorkerReport::windows(
                id,
                Observation::codex(
                    next_sequence(),
                    false,
                    std::iter::once((&key, &limits)),
                    None,
                ),
            )
        });
        self.updated.insert(key.clone(), self.revision);
        self.limits.insert(key, limits);
    }
    /// Project a Claude subscription `rate_limit_event` into `self.limits` so
    /// Desktop and Mobile show Claude limit warnings alongside ChatGPT limits.
    pub(crate) fn update_claude_limit(&mut self, info: &reported::ClaudeLimit) -> bool {
        let used_percent = info
            .utilization
            .filter(|u| u.is_finite() && *u >= 0.)
            .map(|u| (100. * u).round() as i64)
            .or(match info.status.as_str() {
                "rejected" => Some(100),
                "allowed_warning" => Some(90),
                _ => None,
            });
        let Some(used_percent) = used_percent else {
            return false;
        };
        let key = info
            .rate_limit_type
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "claude".into());
        let (limit_name, window_duration_mins) = match info.rate_limit_type.as_deref() {
            Some("five_hour") => ("Claude".into(), Some(300)),
            Some("seven_day") => ("Claude".into(), Some(7 * 1440)),
            Some(kind) if kind.starts_with("seven_day_") => (
                format!(
                    "Claude {}",
                    kind.trim_start_matches("seven_day_").replace('_', " ")
                ),
                Some(7 * 1440),
            ),
            Some(kind) if kind.starts_with("five_hour_") => (
                format!(
                    "Claude {}",
                    kind.trim_start_matches("five_hour_").replace('_', " ")
                ),
                Some(300),
            ),
            Some(kind) if !kind.is_empty() => (format!("Claude {}", kind.replace('_', " ")), None),
            _ => ("Claude".into(), None),
        };
        self.revision += 1;
        self.error = None;
        self.updated.insert(key.clone(), self.revision);
        self.limits.insert(
            key.clone(),
            Limits {
                primary: Some(LimitWindow {
                    used_percent,
                    resets_at: info.resets_at,
                    window_duration_mins,
                }),
                secondary: None,
                limit_name: Some(limit_name),
                limit_id: Some(key),
                plan_type: None,
            },
        );
        true
    }
    pub(crate) fn read(&mut self, data: AccountLimits, requested_at: u64, started: u64) {
        self.loading = false;
        self.error = None;
        let credits = data
            .rate_limit_reset_credits
            .as_ref()
            .map(overview::ResetCredits::from_summary);
        let mut buckets = data.rate_limits_by_limit_id.unwrap_or_default();
        buckets
            .entry(
                data.rate_limits
                    .limit_id
                    .clone()
                    .unwrap_or_else(|| "codex".into()),
            )
            .or_insert(data.rate_limits);
        self.worker_report = self.reporter.map(|id| {
            WorkerReport::windows(
                id,
                Observation::codex(started, true, buckets.iter(), credits),
            )
        });
        self.limits
            .retain(|key, _| self.updated.get(key).is_some_and(|v| *v > requested_at));
        self.updated.retain(|_, v| *v > requested_at);
        for (key, bucket) in buckets {
            self.limits.entry(key).or_insert(bucket);
        }
    }
    /// Only warn about current windows, including a fully exhausted one.
    pub fn closest_limit(&self, now: i64) -> Option<(&str, &LimitWindow)> {
        self.limits
            .iter()
            .flat_map(|(key, bucket)| {
                bucket
                    .windows()
                    .map(move |w| (bucket.limit_name.as_deref().unwrap_or(key), w))
            })
            .filter(|(_, w)| w.used_percent >= 90 && w.resets_at.is_none_or(|t| t > now))
            .max_by_key(|(_, w)| w.used_percent)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn live_limits_win_over_older_reads_and_expired_windows_do_not_warn() {
        let mut usage = Usage::default();
        let bucket = |key: &str, percent: i64| {
            serde_json::from_value::<Limits>(json!({"limitId":key,"primary":{"usedPercent":percent,"resetsAt":200,"windowDurationMins":300}})).unwrap()
        };
        usage.update(bucket("codex", 91));
        usage.read(
            AccountLimits {
                rate_limits: bucket("codex", 20),
                rate_limits_by_limit_id: Some(BTreeMap::from([(
                    "extra".into(),
                    bucket("extra", 40),
                )])),
                rate_limit_reset_credits: None,
            },
            0,
            next_sequence(),
        );
        assert_eq!(usage.limits.len(), 2);
        assert_eq!(usage.closest_limit(199).unwrap().1.used_percent, 91);
        assert!(usage.closest_limit(200).is_none());
    }

    #[test]
    fn claude_subscription_limit_projects_into_usage_limits_for_warnings() {
        let mut usage = Usage::default();
        let warning: reported::ClaudeLimit = serde_json::from_value(json!({
            "status": "allowed_warning",
            "rateLimitType": "five_hour",
            "utilization": 0.93,
            "resetsAt": 500
        }))
        .unwrap();
        assert!(usage.update_claude_limit(&warning));
        let (label, win) = usage.closest_limit(400).unwrap();
        assert_eq!(label, "Claude");
        assert_eq!(win.used_percent, 93);
        assert_eq!(win.window_duration_mins, Some(300));
        assert!(usage.closest_limit(500).is_none());

        let rejected: reported::ClaudeLimit = serde_json::from_value(json!({
            "status": "rejected",
            "rateLimitType": "seven_day_opus",
            "resetsAt": 900
        }))
        .unwrap();
        assert!(usage.update_claude_limit(&rejected));
        let (label, win) = usage.closest_limit(600).unwrap();
        assert_eq!(label, "Claude opus");
        assert_eq!(win.used_percent, 100);
        assert_eq!(win.window_duration_mins, Some(7 * 1440));
    }
}
