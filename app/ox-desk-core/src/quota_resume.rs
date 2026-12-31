//! Quota-reset auto-resume and prompt-cache TTL idle compaction models.
use serde::{Deserialize, Serialize};

/// Negotiated wire capability advertised in `Server::Hello` and `Client::Capabilities`.
pub const CAPABILITY: &str = "quota_resume";

/// Prompt-cache token threshold (`150k` tokens) above which idle threads offer opt-in compaction.
pub const CACHE_COMPACT_MIN_TOKENS: i64 = 150_000;
/// Standard 5-minute (`300s`) ephemeral prompt-cache TTL window.
pub const CACHE_TTL_SECS: i64 = 300;
/// Surface the opt-in compaction chip once an active thread has been idle for ~3.5+ minutes (`210s`),
/// giving the operator time to compact before the 5-minute prompt cache expires.
pub const CACHE_WARN_IDLE_SECS: i64 = 210;
/// Keep the opt-in chip available for up to 15 minutes of idle time so an operator returning
/// slightly later can still 1-tap compact before starting their next large turn.
pub const CACHE_MAX_IDLE_SECS: i64 = 900;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum QuotaResumeState {
    /// Turn ended/failed due to a subscription limit with a known reset timestamp; 1-tap offer ready.
    #[default]
    Available,
    /// Armed by the user; host will automatically resume once `resets_at` passes.
    Armed,
}

/// Projected quota-reset auto-resume state attached to a session (`detail["quota_resume"]`).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct QuotaResumeView {
    pub state: QuotaResumeState,
    /// Unix seconds when the blocking subscription window resets.
    pub resets_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_label: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub armed_at: Option<i64>,
}

impl QuotaResumeView {
    pub fn is_armed(&self) -> bool {
        self.state == QuotaResumeState::Armed
    }

    pub fn countdown_label(&self, now_unix: i64) -> String {
        let remaining = self.resets_at.saturating_sub(now_unix);
        if remaining <= 0 {
            return "resets momentarily".into();
        }
        let hours = remaining / 3600;
        let mins = (remaining % 3600) / 60;
        let secs = remaining % 60;
        if hours >= 24 {
            let days = hours / 24;
            let rem_h = hours % 24;
            if rem_h > 0 {
                format!("in {days}d {rem_h}h")
            } else {
                format!("in {days}d")
            }
        } else if hours > 0 {
            format!("in {hours}h {mins:02}m")
        } else if mins > 0 {
            format!("in {mins}m {secs:02}s")
        } else {
            format!("in {secs}s")
        }
    }

    pub fn banner_text(&self, now_unix: i64) -> String {
        let window = self
            .window_label
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("Subscription limit");
        let countdown = self.countdown_label(now_unix);
        match self.state {
            QuotaResumeState::Available => {
                format!("{window} reached · resets {countdown}")
            }
            QuotaResumeState::Armed => {
                format!("Auto-resume armed · {window} resets {countdown}")
            }
        }
    }
}

/// Projected prompt-cache & idle metadata attached to an active idle session (`detail["cache_compaction"]`).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CacheCompactionView {
    pub prompt_tokens: i64,
    pub cached_tokens: i64,
    /// Unix seconds of the thread's last turn completion or activity.
    pub last_active_at: i64,
    /// Unix seconds when the ephemeral prompt cache expires (`last_active_at + 300`).
    pub cache_expires_at: i64,
    /// True when the runtime supports native `/compact`; false uses summary handoff.
    #[serde(default)]
    pub supports_native_compact: bool,
}

impl CacheCompactionView {
    pub fn should_surface(&self, now_unix: i64, dismissed_for_active_at: Option<i64>) -> bool {
        if self.prompt_tokens < CACHE_COMPACT_MIN_TOKENS || self.last_active_at <= 0 {
            return false;
        }
        if dismissed_for_active_at == Some(self.last_active_at) {
            return false;
        }
        let idle = now_unix.saturating_sub(self.last_active_at);
        (CACHE_WARN_IDLE_SECS..=CACHE_MAX_IDLE_SECS).contains(&idle)
    }

    pub fn chip_label(&self, now_unix: i64) -> String {
        let k = (self.prompt_tokens.max(0) + 500) / 1000;
        let remaining = self.cache_expires_at - now_unix;
        if remaining > 0 {
            let mins = remaining / 60;
            let secs = remaining % 60;
            if mins > 0 {
                format!("{k}k tokens · Compact before cache expires ({mins}m {secs:02}s)")
            } else {
                format!("{k}k tokens · Compact before cache expires ({secs}s)")
            }
        } else {
            format!("{k}k tokens · Compact before next turn")
        }
    }
}
