//! Each subscription a host's harnesses are signed in to, with its plan and the
//! limit windows the stock client reported, as OX Desktop and OX Mobile show it.
//!
//! The numbers come only from what each stock client reports through its own
//! supported interface:
//!
//! - Codex: the app-server's `account/rateLimits/read`, from a live session or
//!   a read the host makes with the same `ox codex --chatgpt` launch.
//! - Claude Code: the `rate_limit_event` frames of a live session, and the
//!   subscription type its initialize reply names. Claude Code offers no
//!   structured usage read outside a session, so between sessions the overview
//!   shows the last report with its age.
//! - Antigravity: the stock CLI's own `agy -p /usage --output-format json`.
//!
//! Nothing here reads a credential or calls a provider endpoint directly.
use super::reported::ReportedWindow;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;

/// A host that lists this serves [`SubscriptionUsage`] in its host info and
/// answers `RefreshSubscriptionUsage`. An older host lists neither, and a
/// client shows the bare `subscription_limits` windows instead.
pub const CAPABILITY: &str = "subscription_usage";

/// The harnesses with subscription limits, in the order they are listed.
pub const HARNESSES: [&str; 3] = ["codex", "claude", "agy"];

/// A host reads the stock clients again when a client asks and the last read
/// is at least this old.
pub const READ_EVERY_SECS: u64 = 300;
/// An explicit refresh still waits this long after the last read.
pub const FORCED_READ_EVERY_SECS: u64 = 30;
/// A report older than this is shown as out of date.
pub const STALE_AFTER_SECS: i64 = 15 * 60;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SubscriptionUsage {
    #[serde(default)]
    pub accounts: Vec<SubscriptionAccount>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SubscriptionAccount {
    /// The harness executable: `codex`, `claude` or `agy`.
    pub harness: String,
    /// The plan as the stock client names it. `None` when it named none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default)]
    pub windows: Vec<ReportedWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_credits: Option<ResetCredits>,
    /// Unix seconds of the newest report. `None` when nothing was reported yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<i64>,
    /// Why the newest read failed, in words the user can act on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Free full resets of the rate limits that Codex reports for the account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ResetCredits {
    pub available: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_expires_at: Option<i64>,
}

/// `rateLimitResetCredits` as Codex's app-server sends it.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResetCreditsSummary {
    available_count: i64,
    #[serde(default)]
    credits: Option<Vec<ResetCredit>>,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResetCredit {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    expires_at: Option<i64>,
}

impl ResetCredits {
    pub(crate) fn from_summary(summary: &ResetCreditsSummary) -> Self {
        let next_expires_at = summary
            .credits
            .iter()
            .flatten()
            .filter(|c| c.status.as_deref().is_none_or(|s| s == "available"))
            .filter_map(|c| c.expires_at)
            .filter(|at| *at > 0)
            .min();
        Self {
            available: summary.available_count.max(0),
            next_expires_at,
        }
    }
}

/// Read an optional field, treating a value of the wrong shape as absent so a
/// newer or older peer cannot fail the whole frame over an extra.
pub fn lenient<'de, D: Deserializer<'de>, T: serde::de::DeserializeOwned>(
    d: D,
) -> Result<Option<T>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(value).ok())
}

/// The plan names Codex's own `/status` uses, keyed by the wire `planType`.
/// A plan newer than this table keeps its wire name, made readable.
pub fn codex_plan_name(plan: &str) -> String {
    match plan {
        "free" => "Free",
        "go" => "Go",
        "plus" => "Plus",
        "pro" => "Pro 200",
        "prolite" => "Pro 100",
        "promax" => "Pro 500",
        "team" | "self_serve_business_usage_based" => "Business",
        "self_serve_business_prolite" => "Business Premium",
        "business" | "enterprise" | "ent26" | "enterprise_cbp_usage_based" => "Enterprise",
        "enterprise_cbp_automation" => "Enterprise (Automation)",
        "edu" => "Edu",
        "edu_plus" => "Edu Plus",
        "edu_pro" => "Edu Pro",
        other => return other.replace('_', " "),
    }
    .into()
}

/// The subscription type Claude Code names, without the product name the
/// row's title already shows.
pub fn claude_plan_name(plan: &str) -> String {
    let plan = plan.trim();
    let plan = plan
        .strip_prefix("Claude ")
        .or_else(|| plan.strip_prefix("claude "))
        .unwrap_or(plan);
    let mut chars = plan.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// The length and scope of a Claude `rateLimitType`, such as `seven_day_opus`.
pub fn claude_window(kind: &str) -> (Option<i64>, Option<String>) {
    let (mins, rest) = if let Some(rest) = kind.strip_prefix("five_hour") {
        (Some(300), rest)
    } else if let Some(rest) = kind.strip_prefix("seven_day") {
        (Some(7 * 1440), rest)
    } else {
        (None, kind)
    };
    let scope = rest.trim_start_matches('_').replace('_', " ");
    let scope = match scope.as_str() {
        "" => None,
        "overage" => Some("Extra usage".into()),
        "oauth apps" => Some("Apps".into()),
        s => Some(title_case(s)),
    };
    (mins, scope)
}

fn title_case(text: &str) -> String {
    text.split(' ')
        .map(|word| {
            let mut chars = word.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().chain(chars).collect::<String>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parse `agy -p /usage --output-format json`: each model group's buckets as
/// windows, keyed by group and window. `remaining_fraction` is what is left.
pub fn antigravity_windows(output: &[u8]) -> Result<BTreeMap<String, Vec<ReportedWindow>>, String> {
    let value: serde_json::Value = serde_json::from_slice(output)
        .map_err(|_| "Antigravity's /usage answer could not be read.".to_owned())?;
    let status = value["status"].as_str().unwrap_or_default();
    if !status.is_empty() && !status.eq_ignore_ascii_case("success") {
        let said = value["error"]
            .as_str()
            .or_else(|| value["response"].as_str())
            .unwrap_or_default()
            .to_lowercase();
        return Err(
            if [
                "auth",
                "sign in",
                "sign-in",
                "login",
                "unauthenticated",
                "401",
                "403",
            ]
            .iter()
            .any(|w| said.contains(w))
            {
                "Sign in to Antigravity: run `agy` on the host.".into()
            } else {
                "Antigravity did not report its usage.".into()
            },
        );
    }
    let groups = value["command"]["data"]["groups"]
        .as_array()
        .ok_or_else(|| "Antigravity's /usage answer named no limits.".to_owned())?;
    let mut buckets = BTreeMap::new();
    for group in groups {
        let name = group["displayName"]
            .as_str()
            .or_else(|| group["name"].as_str())
            .unwrap_or_default()
            .trim();
        let scope = name
            .strip_suffix(" Models")
            .or_else(|| name.strip_suffix(" models"))
            .unwrap_or(name)
            .trim()
            .to_owned();
        for bucket in group["buckets"].as_array().into_iter().flatten() {
            if bucket["disabled"] == true {
                continue;
            }
            let remaining = bucket
                .get("remaining_fraction")
                .or_else(|| bucket.get("remainingFraction"))
                .and_then(|v| v.as_f64())
                .filter(|f| f.is_finite());
            let window = bucket["window"].as_str().unwrap_or_default();
            let mins = match window {
                "5h" => Some(300),
                "weekly" => Some(7 * 1440),
                "daily" => Some(1440),
                _ => None,
            };
            let reset = bucket
                .get("reset_time")
                .or_else(|| bucket.get("resetTime"))
                .and_then(|v| v.as_str())
                .and_then(parse_rfc3339)
                .filter(|at| *at > 0);
            let used = remaining.map(|r| (100. * (1. - r.clamp(0., 1.))).round() as i64);
            let label = bucket["name"].as_str().unwrap_or(window).trim().to_owned();
            let key = format!(
                "{scope}:{}",
                if window.is_empty() { &label } else { window }
            );
            let window = ReportedWindow::new(
                format!("{scope} {label}").trim().to_owned(),
                used,
                None,
                reset,
            )
            .sized(mins, (!scope.is_empty()).then(|| scope.clone()));
            buckets.entry(key).or_insert_with(Vec::new).push(window);
        }
    }
    Ok(buckets)
}

/// Unix seconds of a UTC RFC 3339 time such as `2026-12-12T21:51:23Z`.
pub(crate) fn parse_rfc3339(text: &str) -> Option<i64> {
    let text = text.trim();
    let (date, time) = text.split_once(['T', 't', ' '])?;
    let mut date = date.splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let (clock, offset) = time.split_at(time.find(['Z', 'z', '+', '-'])?);
    let clock = clock.split('.').next()?;
    let mut clock = clock.splitn(3, ':').map(|p| p.parse::<i64>().ok());
    let (hour, minute, second) = (clock.next()??, clock.next()??, clock.next()??);
    let offset = match offset.as_bytes().first() {
        Some(b'Z' | b'z') => 0,
        Some(sign @ (b'+' | b'-')) => {
            let (h, m) = offset[1..].split_once(':')?;
            let minutes = h.parse::<i64>().ok()? * 60 + m.parse::<i64>().ok()?;
            if *sign == b'+' { minutes } else { -minutes }
        }
        _ => return None,
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 {
        return None;
    }
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset * 60)
}

/// The overview an older host's bare `subscription_limits` can still give:
/// its windows, with no plan and no account state.
pub fn from_limits(limits: &BTreeMap<String, Vec<ReportedWindow>>) -> SubscriptionUsage {
    SubscriptionUsage {
        accounts: limits
            .iter()
            .map(|(harness, windows)| SubscriptionAccount {
                harness: harness.clone(),
                plan: None,
                windows: windows.clone(),
                reset_credits: None,
                observed_at: windows.iter().map(|w| w.observed_at).max(),
                problem: None,
            })
            .collect(),
    }
}

// ---- What a screen shows -------------------------------------------------

/// One subscription as a screen lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountView {
    pub harness: String,
    /// The product, such as `Codex`.
    pub title: String,
    pub plan: Option<String>,
    pub windows: Vec<WindowView>,
    /// Free resets Codex granted, such as `1 free reset · next expires in 16d 21h`.
    pub credits: Option<String>,
    /// How current the numbers are: `Updated 5 min ago`, `Not reported yet`,
    /// or why the last read failed.
    pub status: String,
    /// The numbers are old or the last read failed.
    pub stale: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowView {
    pub label: String,
    /// The share used, 0 to 1. `None` when the provider did not say or the
    /// window has reset since.
    pub fraction: Option<f32>,
    /// `88%`, or what is known instead of a percentage.
    pub amount: String,
    pub reset: String,
    /// At or above 90% used, or refused.
    pub warn: bool,
}

pub fn harness_title(harness: &str) -> String {
    match harness {
        "codex" => "Codex".into(),
        "claude" => "Claude".into(),
        "agy" => "Antigravity".into(),
        other => crate::usage::overview::title_case(&other.replace(['_', '-'], " ")),
    }
}

/// What each harness's row says before it has reported anything.
fn waiting(harness: &str) -> &'static str {
    match harness {
        "claude" => "Not reported yet · Claude Code reports limits during a session",
        "codex" | "agy" => "Not reported yet · refresh to ask",
        _ => "Not reported yet",
    }
}

pub fn view(usage: &SubscriptionUsage, now: i64) -> Vec<AccountView> {
    usage
        .accounts
        .iter()
        .map(|account| {
            let mut windows: Vec<_> = account.windows.iter().collect();
            // General limits first, then the shorter window first.
            windows.sort_by_key(|w| (w.scope.is_some(), w.window_mins.unwrap_or(i64::MAX)));
            let windows: Vec<_> = windows.into_iter().map(|w| window_view(w, now)).collect();
            let age = account.observed_at.map(|at| now.saturating_sub(at).max(0));
            let (status, stale) = match (&account.problem, age) {
                (Some(problem), Some(_)) if !windows.is_empty() => {
                    (format!("{problem} Showing the last report."), true)
                }
                (Some(problem), _) => (problem.clone(), true),
                (None, None) => (waiting(&account.harness).into(), false),
                (None, Some(age)) => (format!("Updated {}", ago(age)), age > STALE_AFTER_SECS),
            };
            let credits = account
                .reset_credits
                .as_ref()
                .filter(|c| c.available > 0)
                .map(|c| {
                    let count = if c.available == 1 {
                        "1 free reset".to_owned()
                    } else {
                        format!("{} free resets", c.available)
                    };
                    match c.next_expires_at.filter(|at| *at > now) {
                        Some(at) => format!("{count} · next expires in {}", span(at - now)),
                        None => count,
                    }
                });
            AccountView {
                harness: account.harness.clone(),
                title: harness_title(&account.harness),
                plan: account
                    .plan
                    .as_deref()
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(|p| bounded(p, 32)),
                windows,
                credits,
                status,
                stale,
            }
        })
        .collect()
}

fn window_view(window: &ReportedWindow, now: i64) -> WindowView {
    let span_name = match window.window_mins {
        Some(300) => Some("Session · 5h".to_owned()),
        Some(m) if m > 0 && m < 1440 => Some(format!("Session · {}", span(m * 60))),
        Some(1440) => Some("Daily".into()),
        Some(m) if (7 * 1440..28 * 1440).contains(&m) => Some("Weekly".into()),
        Some(m) if m >= 28 * 1440 => Some("Monthly".into()),
        Some(m) if m > 0 => Some(span(m * 60)),
        _ => None,
    };
    let label = match (span_name, window.scope.as_deref()) {
        (Some(span), Some(scope)) => format!("{span} · {scope}"),
        (Some(span), None) => span,
        (None, Some(scope)) => scope.to_owned(),
        (None, None) => title_case(window.label.trim()),
    };
    let label = bounded(&label, 40);
    let reset_passed = window.resets_at.is_some_and(|at| at <= now);
    if reset_passed {
        return WindowView {
            label,
            fraction: None,
            amount: "—".into(),
            reset: "Reset since the last report".into(),
            warn: false,
        };
    }
    let status = window.status.as_deref().unwrap_or_default();
    let refused = status == "rejected";
    let used = window.used_percent.map(|p| p.clamp(0, 100));
    let (fraction, amount) = match used {
        Some(p) => (Some(p as f32 / 100.), format!("{p}%")),
        None if refused => (Some(1.), "Limit reached".into()),
        None if status == "allowed warning" => (None, "Nearing the limit".into()),
        None if status == "allowed" => (None, "Within the limit".into()),
        None => (None, "Not reported".into()),
    };
    WindowView {
        label,
        fraction,
        amount,
        reset: window.resets_at.map_or_else(
            || "Reset time not reported".into(),
            |at| format!("Resets in {}", span(at - now)),
        ),
        warn: refused || used.is_some_and(|p| p >= 90),
    }
}

/// The fullest current window across every subscription, for a compact
/// indicator: the harness title, the window label and the percent used.
pub fn headline(usage: &SubscriptionUsage, now: i64) -> Option<(String, String, i64)> {
    usage
        .accounts
        .iter()
        .flat_map(|account| account.windows.iter().map(move |w| (account, w)))
        .filter(|(_, w)| w.resets_at.is_none_or(|at| at > now))
        .filter_map(|(account, w)| {
            let used = w
                .used_percent
                .map(|p| p.clamp(0, 100))
                .or_else(|| (w.status.as_deref() == Some("rejected")).then_some(100))?;
            Some((
                harness_title(&account.harness),
                window_view(w, now).label,
                used,
            ))
        })
        .max_by_key(|(_, _, used)| *used)
}

/// A duration as the panel shows time to reset: `45m`, `2h 48m`, `3d 13h`.
pub fn span(seconds: i64) -> String {
    let seconds = seconds.max(0);
    if seconds < 60 {
        return "under a minute".into();
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{minutes}m");
    }
    let (hours, minutes) = (minutes / 60, minutes % 60);
    if hours < 24 {
        return if minutes == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {minutes}m")
        };
    }
    let (days, hours) = (hours / 24, hours % 24);
    if days > 99 {
        return "more than 99 days".into();
    }
    if hours == 0 {
        format!("{days}d")
    } else {
        format!("{days}d {hours}h")
    }
}

/// How long ago a report arrived: `just now`, `5 min ago`, `3 h ago`, `2 d ago`.
pub fn ago(seconds: i64) -> String {
    match seconds.max(0) {
        s if s < 60 => "just now".into(),
        s if s < 3600 => format!("{} min ago", s / 60),
        s if s < 86_400 => format!("{} h ago", s / 3600),
        s => format!("{} d ago", s / 86_400),
    }
}

fn bounded(text: &str, max: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= max {
        text
    } else {
        let mut short: String = text.chars().take(max.saturating_sub(1)).collect();
        short.push('…');
        short
    }
}

#[cfg(test)]
mod tests;
