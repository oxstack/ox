//! Pre-run Execution Planner uniting gateway routes, subscription quota windows,
//! paired host hardware/load inventory, and `ox-memory` `RoutingPolicy` rules.
//!
//! Invariants (`AGENTS.md`):
//! - Strictly optional: never blocks direct Send (defaults match stock Claude Code & Codex).
//! - Zero silent billing changes: switching from `Subscription` to `Api` (or to another
//!   subscription/API provider) always sets `billing_changes_from_current = true` and emits
//!   an explicit `"Billing change"` badge requiring user selection.
//! - Respects `route_sensitivity_ceiling`: `PlanPreset::LocalPrivate` only recommends
//!   routes meeting `Sensitivity::LocalOnly` / local-only inference policy (never Antigravity
//!   or cloud subscription accounts).

use crate::{
    host_protocol::HostResources,
    runtime::{Billing, Route, Runtime, same_api_provider},
    usage::overview::SubscriptionUsage,
};
use ox_memory::{Kind, MemoryEntry, Sensitivity};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const CAPABILITY: &str = "execution_planner";
pub const MAX_DRAFT_HINT_BYTES: usize = 2048;

/// Pre-run routing preset offered in the Execution Planner sheet.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PlanPreset {
    CurrentSubscription,
    FastApi,
    Economical,
    ParallelFleet,
    LocalPrivate,
}

impl PlanPreset {
    pub const ALL: [Self; 5] = [
        Self::CurrentSubscription,
        Self::FastApi,
        Self::Economical,
        Self::ParallelFleet,
        Self::LocalPrivate,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::CurrentSubscription => "Current subscription",
            Self::FastApi => "Fast API",
            Self::Economical => "Economical",
            Self::ParallelFleet => "Parallel fleet",
            Self::LocalPrivate => "Local private",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::CurrentSubscription => "Included account quota on your active route",
            Self::FastApi => "Low-latency API route for quick iterations",
            Self::Economical => "Cost-efficient model or spare subscription headroom",
            Self::ParallelFleet => "Least-loaded capable host across your paired fleet",
            Self::LocalPrivate => "On-device / local-only inference keeping data on the host",
        }
    }
}

/// Data boundary badge displayed on each pre-run execution option.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PrivacyBadge {
    LocalOnly,
    Private,
    Standard,
}

impl PrivacyBadge {
    pub fn label(self) -> &'static str {
        match self {
            Self::LocalOnly => "Local only",
            Self::Private => "Private",
            Self::Standard => "Standard",
        }
    }
}

/// Client request for an on-demand pre-run execution plan snapshot.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ExecutionPlanRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    /// Optional bounded draft excerpt used solely to match `ox-memory` `RoutingPolicy` rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_hint: Option<String>,
}

impl ExecutionPlanRequest {
    pub fn is_valid(&self) -> bool {
        self.thread
            .as_deref()
            .is_none_or(|t| !t.is_empty() && t.len() <= 256 && !t.chars().any(char::is_control))
            && self
                .draft_hint
                .as_deref()
                .is_none_or(|h| h.len() <= MAX_DRAFT_HINT_BYTES)
    }
}

/// One concrete, selectable pre-run execution plan option.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PlanOption {
    pub preset: PlanPreset,
    pub route: Route,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Display name of the execution host (e.g. `"this computer"` or `"mac-studio"`).
    pub host: String,
    /// Stable host identifier when targeting a paired worker host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    /// True when `host_id` targets a remote paired host rather than the current host.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub remote_host: bool,
    pub billing_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_remaining_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_reset_at: Option<i64>,
    pub host_load_label: String,
    pub privacy_badge: PrivacyBadge,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tradeoff_badges: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub policy_matches: Vec<String>,
    #[serde(default)]
    pub billing_changes_from_current: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Explanation when a preset has no eligible route on the host/fleet (e.g. no `LocalOnly` route).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UnavailablePreset {
    pub preset: PlanPreset,
    pub reason: String,
}

/// Complete pre-run execution plan snapshot returned by `ox-host`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ExecutionPlan {
    pub current_route: Route,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_model: Option<String>,
    pub current_host: String,
    #[serde(default)]
    pub generated_at: i64,
    pub options: Vec<PlanOption>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unavailable: Vec<UnavailablePreset>,
}

/// One candidate host (local or linked peer) considered by the Execution Planner.
#[derive(Clone, Debug)]
pub struct PlannerHostCandidate {
    pub id: String,
    pub name: String,
    pub is_local: bool,
    pub online: bool,
    pub has_project: bool,
    pub may_launch: bool,
    pub supports_move: bool,
    pub routes_known: bool,
    pub by_name_only: bool,
    pub allow_local_only: bool,
    pub routes: Vec<Route>,
    pub resources: Option<HostResources>,
    pub labels: Vec<String>,
}

/// Pure inputs required to compute an [`ExecutionPlan`] without I/O.
#[derive(Clone, Debug)]
pub struct PlannerInputs<'a> {
    pub current_route: Route,
    pub current_model: Option<String>,
    /// True when planning for an already started session (`MoveSession` preserves exact `current_route`).
    pub has_existing_session: bool,
    pub draft_hint: &'a str,
    pub local_host_id: &'a str,
    pub local_host_name: &'a str,
    pub local_routes: &'a [Route],
    pub local_resources: Option<&'a HostResources>,
    pub subscription_usage: Option<&'a SubscriptionUsage>,
    pub peer_hosts: &'a [PlannerHostCandidate],
    pub routing_policies: &'a [MemoryEntry],
    /// Whether `OX_MEMORY_ALLOW_LOCAL_ONLY=1` is enabled on the local host.
    pub allow_local_only: bool,
    /// Optional explicit sensitivity ceiling override (`OX_MEMORY_MAX_SENSITIVITY`).
    pub sensitivity_cap: Option<Sensitivity>,
    /// Aliases backed by loopback or local-inference providers in `codeox.toml` (e.g. `ollama/*`).
    pub local_api_aliases: &'a BTreeSet<String>,
    pub now_secs: i64,
}

/// Whether switching from `current` to `candidate` changes billing or provider account.
pub fn route_billing_changed(current: &Route, candidate: &Route) -> bool {
    match (&current.billing, &candidate.billing) {
        (Billing::Subscription, Billing::Subscription) => current.runtime != candidate.runtime,
        (Billing::Subscription, Billing::Api(_)) | (Billing::Api(_), Billing::Subscription) => true,
        (Billing::Api(a), Billing::Api(b)) => !same_api_provider(a, b),
    }
}

/// Effective sensitivity ceiling for a candidate route under the host's configured bounds.
pub fn route_ceiling(
    route: &Route,
    allow_local_only: bool,
    is_local_route: bool,
    cap: Option<Sensitivity>,
) -> Sensitivity {
    // Antigravity always uses Google inference and can never satisfy LocalOnly.
    // Cloud subscription accounts (ChatGPT, Claude) also never satisfy LocalOnly.
    let base = if allow_local_only
        && is_local_route
        && route.runtime != Runtime::Antigravity
        && route.is_api()
    {
        Sensitivity::LocalOnly
    } else {
        Sensitivity::Private
    };
    cap.map_or(base, |c| base.min(c))
}

/// Authoritatively classify whether a configured provider `base_url` genuinely targets
/// a local/loopback endpoint (`127.0.0.1`, `127.0.0.0/8`, `localhost`, `*.localhost`,
/// `[::1]`, or a Unix domain socket) with zero cloud network egress.
pub fn is_local_inference_endpoint(base_url: &str) -> bool {
    let trimmed = base_url.trim();
    if trimmed.is_empty()
        || trimmed == "<existing private value>"
        || trimmed.chars().any(char::is_control)
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("unix:")
        .or_else(|| lower.strip_prefix("http+unix://"))
        .or_else(|| lower.strip_prefix("https+unix://"))
    {
        let path_part = rest.trim_start_matches('/');
        return !path_part.is_empty() && !rest.contains('@');
    }
    if trimmed.starts_with('/') && !trimmed.starts_with("//") {
        return !trimmed.contains(['?', '#', '@', ' ']);
    }
    let after_scheme = if lower.starts_with("http://") {
        &trimmed[7..]
    } else if lower.starts_with("https://") {
        &trimmed[8..]
    } else {
        return false;
    };
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    if let Some(inside_start) = authority.strip_prefix('[') {
        let Some(close_idx) = inside_start.find(']') else {
            return false;
        };
        let ipv6_str = &inside_start[..close_idx];
        let after_bracket = &inside_start[close_idx + 1..];
        if !after_bracket.is_empty() {
            let Some(port_str) = after_bracket.strip_prefix(':') else {
                return false;
            };
            if !port_str.parse::<u16>().is_ok_and(|p| p > 0) {
                return false;
            }
        }
        let Ok(ipv6) = ipv6_str.parse::<std::net::Ipv6Addr>() else {
            return false;
        };
        return ipv6.is_loopback() || ipv6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback());
    }
    let host = if let Some((h, port_str)) = authority.split_once(':') {
        if port_str.contains(':') || !port_str.parse::<u16>().is_ok_and(|p| p > 0) {
            return false;
        }
        h
    } else {
        authority
    };
    if host.is_empty() {
        return false;
    }
    if let Ok(ipv4) = host.parse::<std::net::Ipv4Addr>() {
        return ipv4.is_loopback();
    }
    let normalized = host.strip_suffix('.').unwrap_or(host);
    let lower_host = normalized.to_ascii_lowercase();
    lower_host == "localhost"
        || lower_host
            .strip_suffix(".localhost")
            .is_some_and(|sub| !sub.is_empty())
}

/// Resolved provider endpoint lookup built from OX's authoritative settings snapshot
/// (matching `ProviderRegistry::resolve`: exact alias -> `<provider>/<id>` -> unambiguous bare ID).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProviderEndpointClassifier {
    providers: BTreeMap<String, bool>,
    explicit_aliases: BTreeMap<String, bool>,
    upstream_ids: BTreeMap<String, Vec<bool>>,
    legacy_is_local: Option<bool>,
}

impl ProviderEndpointClassifier {
    pub fn record_provider(&mut self, id: impl Into<String>, base_url: &str) {
        let id = id.into();
        if !id.is_empty() {
            self.providers
                .insert(id, is_local_inference_endpoint(base_url));
        }
    }

    pub fn record_model(&mut self, provider_id: &str, model_id: Option<&str>, alias: Option<&str>) {
        let is_local = self.providers.get(provider_id).copied().unwrap_or(false);
        let resolved_alias = match alias.filter(|a| !a.is_empty()) {
            Some(a) => Some(a.to_owned()),
            None => model_id
                .filter(|id| !id.is_empty())
                .map(|id| format!("{provider_id}/{id}")),
        };
        if let Some(exact_alias) = resolved_alias {
            self.explicit_aliases.insert(exact_alias, is_local);
        }
        if let Some(id) = model_id.filter(|id| !id.is_empty()) {
            self.upstream_ids
                .entry(id.to_owned())
                .or_default()
                .push(is_local);
        }
    }

    pub fn set_legacy_base_url(&mut self, base_url: &str) {
        self.legacy_is_local = Some(is_local_inference_endpoint(base_url));
    }

    pub fn is_local_alias(&self, alias: &str) -> bool {
        if let Some(&is_local) = self.explicit_aliases.get(alias) {
            return is_local;
        }
        if let Some((prefix, rest)) = alias.split_once('/')
            && !rest.is_empty()
            && let Some(&is_local) = self.providers.get(prefix)
        {
            return is_local;
        }
        if let Some(matches) = self.upstream_ids.get(alias)
            && matches.len() == 1
        {
            return matches[0];
        }
        if self.providers.is_empty()
            && let Some(is_local) = self.legacy_is_local
        {
            return is_local;
        }
        false
    }

    pub fn verified_local_aliases(&self, routes: &[Route]) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for route in routes {
            if route.is_api()
                && let Billing::Api(alias) = &route.billing
                && self.is_local_alias(alias)
            {
                out.insert(alias.clone());
            }
        }
        out
    }
}

/// True only when an API alias resolves to a verified local/loopback provider endpoint.
/// Provider-name prefixes alone (such as `"ollama/foo"`) are never accepted without a
/// verified local `base_url`.
pub fn is_local_inference_alias(alias: &str, verified_local_aliases: &BTreeSet<String>) -> bool {
    verified_local_aliases.contains(alias)
}

/// Human-readable hardware & load pill for a host resource sample.
pub fn format_host_load_label(host_name: &str, resources: Option<&HostResources>) -> String {
    let Some(r) = resources else {
        return format!("{host_name} · load unknown");
    };
    let load_part = if let Some(cpu_pct) = r.cpu_usage_percent {
        format!("{:.0}% CPU", cpu_pct.clamp(0.0, 100.0))
    } else if let Some(cpus) = r.cpus.filter(|c| *c > 0) {
        let pct = ((r.load_one_minute / cpus as f64) * 100.0)
            .round()
            .clamp(0.0, 999.0);
        format!("{pct:.0}% load ({cpus}c)")
    } else {
        format!("load {:.1}", r.load_one_minute)
    };
    let free_gb = r.available_memory / 1_000_000_000;
    let mem_part = if r.total_memory > 0 {
        format!("{free_gb} GB free")
    } else {
        String::new()
    };
    let gpu_part = r.gpus.first().map(|g| {
        let short: String = g.chars().take(18).collect();
        short
    });
    let mut parts = vec![host_name.to_owned(), load_part];
    if !mem_part.is_empty() {
        parts.push(mem_part);
    }
    if let Some(gpu) = gpu_part {
        parts.push(gpu);
    } else if r.running_workers > 0 {
        parts.push(format!("{} active", r.running_workers));
    }
    parts.join(" · ")
}

fn host_headroom_score(resources: Option<&HostResources>) -> f64 {
    let Some(r) = resources else {
        return 0.25;
    };
    let cpu_free = if let Some(pct) = r.cpu_usage_percent {
        1.0 - (f64::from(pct.clamp(0.0, 100.0)) / 100.0)
    } else {
        1.0 - (r.load_one_minute / r.cpus.unwrap_or(1).max(1) as f64)
    };
    let mem_free = if r.total_memory > 0 {
        r.available_memory as f64 / r.total_memory as f64
    } else {
        0.5
    };
    cpu_free.min(mem_free) - (r.running_workers as f64 * 0.03)
}

fn subscription_quota(
    route: &Route,
    usage: Option<&SubscriptionUsage>,
    now_secs: i64,
) -> (Option<u8>, Option<i64>, Option<String>) {
    if route.is_api() {
        return (None, None, None);
    }
    let Some(usage) = usage else {
        return (None, None, None);
    };
    let harness = route.runtime.executable();
    let Some(account) = usage.accounts.iter().find(|a| a.harness == harness) else {
        return (None, None, None);
    };
    let mut tightest_used: Option<i64> = None;
    let mut tightest_reset: Option<i64> = None;
    for w in &account.windows {
        if w.resets_at.is_some_and(|at| at <= now_secs) {
            continue;
        }
        let used = w
            .used_percent
            .map(|p| p.clamp(0, 100))
            .or_else(|| (w.status.as_deref() == Some("rejected")).then_some(100));
        if let Some(u) = used
            && tightest_used.is_none_or(|prev| u > prev)
        {
            tightest_used = Some(u);
            tightest_reset = w.resets_at;
        }
    }
    let remaining = tightest_used.map(|u| (100 - u).clamp(0, 100) as u8);
    let warning = match remaining {
        Some(0) => Some(format!(
            "{} subscription limit reached.",
            route.runtime.name()
        )),
        Some(pct) if pct <= 15 => Some(format!(
            "Only {pct}% remaining in current {} quota window.",
            route.runtime.name()
        )),
        _ => account.problem.clone(),
    };
    (remaining, tightest_reset, warning)
}

fn billing_label_for(route: &Route, usage: Option<&SubscriptionUsage>) -> String {
    if route.is_acp_profile() {
        return route.label();
    }
    match &route.billing {
        Billing::Subscription => {
            let harness = route.runtime.executable();
            let plan = usage
                .and_then(|u| u.accounts.iter().find(|a| a.harness == harness))
                .and_then(|a| a.plan.as_deref())
                .filter(|p| !p.trim().is_empty());
            match plan {
                Some(plan) => format!("{} ({plan})", route.label()),
                None => route.label(),
            }
        }
        Billing::Api(alias) => match alias.split_once('/') {
            Some((provider, _)) => format!("API · {provider}"),
            None => format!("API · {alias}"),
        },
    }
}

fn model_for_route(
    route: &Route,
    current_route: &Route,
    current_model: Option<&str>,
) -> Option<String> {
    if route.is_acp_profile() {
        return (route == current_route)
            .then(|| current_model.map(str::to_owned))
            .flatten();
    }
    match &route.billing {
        Billing::Api(alias) => Some(alias.clone()),
        Billing::Subscription if route == current_route => current_model.map(str::to_owned),
        Billing::Subscription => None,
    }
}

fn is_fast_alias(alias: &str) -> bool {
    let lower = alias.to_ascii_lowercase();
    [
        "fast",
        "flash",
        "haiku",
        "mini",
        "nano",
        "instant",
        "turbo",
        "groq/",
        "cerebras/",
        "fireworks/",
        "codex-mini",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn is_economical_alias(alias: &str) -> bool {
    let lower = alias.to_ascii_lowercase();
    [
        "mini",
        "nano",
        "haiku",
        "flash",
        "lite",
        "small",
        "8b",
        "14b",
        "32b",
        "deepseek",
        "qwen",
        "openrouter/",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn matched_policies(
    entries: &[MemoryEntry],
    route: &Route,
    is_local_route: bool,
    preset: PlanPreset,
    ceiling: Sensitivity,
    draft_hint: &str,
) -> Vec<String> {
    let hint_lower = draft_hint.to_ascii_lowercase();
    let runtime_lower = route.runtime.name().to_ascii_lowercase();
    let mut matches = Vec::new();
    for entry in entries {
        if entry.deleted
            || entry.kind != Kind::RoutingPolicy
            || entry.sensitivity > ceiling
            || entry.is_stale(None)
        {
            continue;
        }
        let text_lower = entry.text.to_ascii_lowercase();
        let mentions_route = text_lower.contains(&runtime_lower)
            || text_lower.contains(route.runtime.executable())
            || match &route.billing {
                Billing::Subscription => text_lower.contains("subscription"),
                Billing::Api(alias) => {
                    let provider = alias
                        .split('/')
                        .next()
                        .unwrap_or(alias)
                        .to_ascii_lowercase();
                    text_lower.contains(&provider) || text_lower.contains("api")
                }
            };
        let mentions_preset = match preset {
            PlanPreset::CurrentSubscription => text_lower.contains("subscription"),
            PlanPreset::FastApi => text_lower.contains("fast") || text_lower.contains("latency"),
            PlanPreset::Economical => {
                text_lower.contains("cheap")
                    || text_lower.contains("econom")
                    || text_lower.contains("cost")
                    || text_lower.contains("budget")
            }
            PlanPreset::ParallelFleet => {
                text_lower.contains("worker")
                    || text_lower.contains("fleet")
                    || text_lower.contains("parallel")
                    || text_lower.contains("remote")
            }
            PlanPreset::LocalPrivate => {
                text_lower.contains("local")
                    || text_lower.contains("private")
                    || text_lower.contains("confidential")
            }
        };
        let mentions_hint = !hint_lower.trim().is_empty()
            && hint_lower
                .split(|c: char| !c.is_alphanumeric())
                .filter(|tok| tok.len() >= 4)
                .any(|tok| text_lower.contains(tok) || entry.tags.iter().any(|t| t.contains(tok)));
        if (mentions_route && (mentions_preset || mentions_hint || entry.pin))
            || (mentions_preset && mentions_hint)
            || (is_local_route && text_lower.contains("local"))
        {
            matches.push(entry.text.clone());
            if matches.len() >= 3 {
                break;
            }
        }
    }
    matches
}

#[allow(clippy::too_many_arguments)]
fn make_option(
    preset: PlanPreset,
    route: Route,
    host_name: &str,
    host_id: Option<String>,
    remote_host: bool,
    resources: Option<&HostResources>,
    allow_local_only: bool,
    inputs: &PlannerInputs<'_>,
    mut extra_badges: Vec<String>,
    mut extra_warnings: Vec<String>,
) -> PlanOption {
    let is_local_alias = route.is_api()
        && matches!(&route.billing, Billing::Api(alias)
            if is_local_inference_alias(alias, inputs.local_api_aliases));
    let ceiling = route_ceiling(
        &route,
        allow_local_only && !remote_host,
        is_local_alias,
        inputs.sensitivity_cap,
    );
    let privacy_badge = match ceiling {
        Sensitivity::LocalOnly => PrivacyBadge::LocalOnly,
        Sensitivity::Private => PrivacyBadge::Private,
        Sensitivity::Public => PrivacyBadge::Standard,
    };
    let billing_changes_from_current = route_billing_changed(&inputs.current_route, &route);
    let mut tradeoff_badges = Vec::new();
    if billing_changes_from_current {
        tradeoff_badges.push("Billing change".to_owned());
    } else {
        tradeoff_badges.push("Same billing".to_owned());
    }
    tradeoff_badges.append(&mut extra_badges);

    let (quota_remaining_pct, quota_reset_at, quota_warning) =
        subscription_quota(&route, inputs.subscription_usage, inputs.now_secs);
    if let Some(w) = quota_warning {
        extra_warnings.push(w);
    }
    let policy_matches = matched_policies(
        inputs.routing_policies,
        &route,
        is_local_alias,
        preset,
        ceiling,
        inputs.draft_hint,
    );
    PlanOption {
        preset,
        model: model_for_route(
            &route,
            &inputs.current_route,
            inputs.current_model.as_deref(),
        ),
        billing_label: billing_label_for(&route, inputs.subscription_usage),
        route,
        host: host_name.to_owned(),
        host_id,
        remote_host,
        quota_remaining_pct,
        quota_reset_at,
        host_load_label: format_host_load_label(host_name, resources),
        privacy_badge,
        tradeoff_badges,
        policy_matches,
        billing_changes_from_current,
        warnings: extra_warnings,
    }
}

/// Compute a concrete, deterministic [`ExecutionPlan`] from the host's live state.
pub fn build_execution_plan(inputs: &PlannerInputs<'_>) -> ExecutionPlan {
    let mut options = Vec::new();
    let mut unavailable = Vec::new();

    // Keep `inputs.current_route` distinct as the session's historical/active baseline;
    // recommendation candidates come strictly from currently available `inputs.local_routes`.
    let local_routes: &[Route] = inputs.local_routes;
    let current_available = local_routes.contains(&inputs.current_route);

    // 1. CurrentSubscription: prefer current route if it is an available subscription,
    // else best currently available subscription route with headroom.
    let subscription_route =
        if current_available && matches!(inputs.current_route.billing, Billing::Subscription) {
            Some(inputs.current_route.clone())
        } else {
            local_routes
                .iter()
                .filter(|r| matches!(r.billing, Billing::Subscription))
                .max_by_key(|r| {
                    subscription_quota(r, inputs.subscription_usage, inputs.now_secs)
                        .0
                        .unwrap_or(50)
                })
                .cloned()
        };
    if let Some(sub_route) = subscription_route {
        let mut badges = vec!["Included quota".to_owned()];
        if sub_route == inputs.current_route {
            badges.push("Active route".to_owned());
        }
        options.push(make_option(
            PlanPreset::CurrentSubscription,
            sub_route,
            inputs.local_host_name,
            Some(inputs.local_host_id.to_owned()),
            false,
            inputs.local_resources,
            inputs.allow_local_only,
            inputs,
            badges,
            Vec::new(),
        ));
    } else {
        let reason = if !current_available
            && matches!(inputs.current_route.billing, Billing::Subscription)
        {
            format!(
                "{} is no longer signed in or available on this host.",
                inputs.current_route.label()
            )
        } else {
            "No subscription-backed harness is signed in on this host.".into()
        };
        unavailable.push(UnavailablePreset {
            preset: PlanPreset::CurrentSubscription,
            reason,
        });
    }

    // 2. FastApi: prefer fast/low-latency non-local API route, else any API route.
    let api_routes: Vec<&Route> = local_routes.iter().filter(|r| r.is_api()).collect();
    let fast_route = api_routes
        .iter()
        .copied()
        .find(|r| {
            matches!(&r.billing, Billing::Api(alias)
                if is_fast_alias(alias) && !is_local_inference_alias(alias, inputs.local_api_aliases))
        })
        .or_else(|| {
            api_routes.iter().copied().find(|r| {
                matches!(&r.billing, Billing::Api(alias)
                    if !is_local_inference_alias(alias, inputs.local_api_aliases))
            })
        })
        .or_else(|| api_routes.first().copied())
        .cloned();
    if let Some(route) = fast_route {
        options.push(make_option(
            PlanPreset::FastApi,
            route,
            inputs.local_host_name,
            Some(inputs.local_host_id.to_owned()),
            false,
            inputs.local_resources,
            inputs.allow_local_only,
            inputs,
            vec!["Low latency".to_owned(), "Metered API".to_owned()],
            Vec::new(),
        ));
    } else {
        unavailable.push(UnavailablePreset {
            preset: PlanPreset::FastApi,
            reason: "Configure an API provider key or model alias to use Fast API.".into(),
        });
    }

    // 3. Economical: prefer economical API alias or subscription route with highest remaining quota %.
    let econ_api = api_routes
        .iter()
        .copied()
        .find(|r| matches!(&r.billing, Billing::Api(alias) if is_economical_alias(alias)))
        .cloned();
    let best_sub_headroom = local_routes
        .iter()
        .filter(|r| matches!(r.billing, Billing::Subscription))
        .map(|r| {
            let (rem, _, _) = subscription_quota(r, inputs.subscription_usage, inputs.now_secs);
            (r, rem.unwrap_or(50))
        })
        .max_by_key(|(_, rem)| *rem);
    let economical_choice = match (econ_api, best_sub_headroom) {
        (Some(api_r), Some((sub_r, rem)))
            if rem >= 70 && matches!(inputs.current_route.billing, Billing::Subscription) =>
        {
            if *sub_r != inputs.current_route {
                Some((sub_r.clone(), vec!["Spare quota headroom".to_owned()]))
            } else {
                Some((
                    api_r,
                    vec!["Low token cost".to_owned(), "Metered API".to_owned()],
                ))
            }
        }
        (Some(api_r), _) => Some((
            api_r,
            vec!["Low token cost".to_owned(), "Metered API".to_owned()],
        )),
        (None, Some((sub_r, _))) => Some((sub_r.clone(), vec!["Zero API spend".to_owned()])),
        (None, None) => None,
    };
    if let Some((route, badges)) = economical_choice {
        options.push(make_option(
            PlanPreset::Economical,
            route,
            inputs.local_host_name,
            Some(inputs.local_host_id.to_owned()),
            false,
            inputs.local_resources,
            inputs.allow_local_only,
            inputs,
            badges,
            Vec::new(),
        ));
    }

    // 4. ParallelFleet: pick least-loaded eligible paired peer host (or an available local worker-capable route).
    // For an existing session (`has_existing_session`), `MoveSession` preserves the thread's exact
    // `(runtime, billing)` route and cannot switch routes mid-thread, so only paired hosts that
    // support session moves and have verified availability of `inputs.current_route` are eligible.
    let best_peer = inputs
        .peer_hosts
        .iter()
        .filter(|h| {
            !h.is_local
                && h.online
                && !h.by_name_only
                && !h.routes.is_empty()
                && if inputs.has_existing_session {
                    h.supports_move
                        && h.routes_known
                        && inputs.current_route.runtime.supports_session_moves()
                        && h.routes.contains(&inputs.current_route)
                } else {
                    h.may_launch
                }
        })
        .max_by(|a, b| {
            host_headroom_score(a.resources.as_ref())
                .total_cmp(&host_headroom_score(b.resources.as_ref()))
                .then_with(|| a.has_project.cmp(&b.has_project))
        });
    let local_worker_route = if current_available && inputs.current_route.runtime.supports_workers()
    {
        Some(inputs.current_route.clone())
    } else {
        local_routes
            .iter()
            .find(|r| r.runtime.supports_workers())
            .cloned()
    };
    if let Some(peer) = best_peer {
        let peer_route = if inputs.has_existing_session {
            inputs.current_route.clone()
        } else {
            peer.routes
                .iter()
                .find(|r| **r == inputs.current_route && r.runtime.supports_workers())
                .or_else(|| peer.routes.iter().find(|r| r.runtime.supports_workers()))
                .unwrap_or(&peer.routes[0])
                .clone()
        };
        let mut warnings = Vec::new();
        if !peer.has_project {
            warnings.push(format!(
                "{} does not list a local checkout for this project yet.",
                peer.name
            ));
        }
        let mut badges = vec!["Fleet offload".to_owned()];
        if peer.resources.as_ref().is_some_and(|r| !r.gpus.is_empty()) {
            badges.push("GPU host".to_owned());
        }
        options.push(make_option(
            PlanPreset::ParallelFleet,
            peer_route,
            &peer.name,
            Some(peer.id.clone()),
            true,
            peer.resources.as_ref(),
            false,
            inputs,
            badges,
            warnings,
        ));
    } else if let Some(worker_route) = local_worker_route {
        options.push(make_option(
            PlanPreset::ParallelFleet,
            worker_route,
            inputs.local_host_name,
            Some(inputs.local_host_id.to_owned()),
            false,
            inputs.local_resources,
            inputs.allow_local_only,
            inputs,
            vec!["Local worktree workers".to_owned()],
            vec!["No online paired worker hosts; parallel workers run locally.".to_owned()],
        ));
    } else {
        unavailable.push(UnavailablePreset {
            preset: PlanPreset::ParallelFleet,
            reason: "Pair another OX host or select a worker-capable runtime.".into(),
        });
    }

    // 5. LocalPrivate: STRICTLY only routes whose resolved provider endpoint is verified local
    // and whose route ceiling meets `Sensitivity::LocalOnly`!
    // Never recommends Antigravity or any cloud subscription / non-local API route.
    let local_private_route = local_routes
        .iter()
        .find(|r| {
            r.runtime != Runtime::Antigravity
                && r.is_api()
                && matches!(&r.billing, Billing::Api(alias)
                    if is_local_inference_alias(alias, inputs.local_api_aliases))
                && route_ceiling(r, inputs.allow_local_only, true, inputs.sensitivity_cap)
                    == Sensitivity::LocalOnly
        })
        .cloned();
    if let Some(route) = local_private_route {
        options.push(make_option(
            PlanPreset::LocalPrivate,
            route,
            inputs.local_host_name,
            Some(inputs.local_host_id.to_owned()),
            false,
            inputs.local_resources,
            inputs.allow_local_only,
            inputs,
            vec![
                "On-device inference".to_owned(),
                "Zero cloud egress".to_owned(),
            ],
            Vec::new(),
        ));
    } else {
        let has_local_alias = local_routes.iter().any(|r| {
            r.runtime != Runtime::Antigravity
                && r.is_api()
                && matches!(&r.billing, Billing::Api(alias)
                    if is_local_inference_alias(alias, inputs.local_api_aliases))
        });
        let reason = if has_local_alias && !inputs.allow_local_only {
            "Local model alias detected, but OX_MEMORY_ALLOW_LOCAL_ONLY=1 is not enabled on this host.".into()
        } else {
            "Configure a local inference provider (loopback or Unix socket base_url) with OX_MEMORY_ALLOW_LOCAL_ONLY=1.".into()
        };
        unavailable.push(UnavailablePreset {
            preset: PlanPreset::LocalPrivate,
            reason,
        });
    }

    ExecutionPlan {
        current_route: inputs.current_route.clone(),
        current_model: inputs.current_model.clone(),
        current_host: inputs.local_host_name.to_owned(),
        generated_at: inputs.now_secs,
        options,
        unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::{overview::SubscriptionAccount, reported::ReportedWindow};
    use ox_memory::Scope;

    fn sample_resources(load: f64, free_gb: u64, gpus: Vec<String>) -> HostResources {
        HostResources {
            os: "linux".into(),
            arch: "x86_64".into(),
            gpus,
            cpus: Some(16),
            total_memory: 64_000_000_000,
            available_memory: free_gb * 1_000_000_000,
            load_one_minute: load,
            cpu_usage_percent: Some((load as f32 / 16.0) * 100.0),
            running_workers: 1,
        }
    }

    #[test]
    fn switching_subscription_to_api_or_provider_always_flags_billing_change() {
        let codex_sub = Route::CODEX_SUBSCRIPTION;
        let claude_sub = Runtime::Claude.route(None);
        let openai_api = Route::codex_api("openai/gpt-5-mini".into());
        let openrouter_api = Route::codex_api("openrouter/qwen3-coder".into());
        let openai_other = Route::codex_api("openai/o3".into());

        assert!(!route_billing_changed(&codex_sub, &codex_sub));
        assert!(route_billing_changed(&codex_sub, &claude_sub));
        assert!(route_billing_changed(&codex_sub, &openai_api));
        assert!(route_billing_changed(&openai_api, &codex_sub));
        assert!(route_billing_changed(&openai_api, &openrouter_api));
        assert!(!route_billing_changed(&openai_api, &openai_other));

        let usage = SubscriptionUsage {
            accounts: vec![SubscriptionAccount {
                harness: "codex".into(),
                plan: Some("Pro 200".into()),
                windows: vec![ReportedWindow::new(
                    "5h".into(),
                    Some(88),
                    None,
                    Some(1_800_003_600),
                )],
                reset_credits: None,
                observed_at: Some(1_800_000_000),
                problem: None,
            }],
        };
        let policy = MemoryEntry {
            id: "pol-1".into(),
            scope: Scope::Global,
            kind: Kind::RoutingPolicy,
            sensitivity: Sensitivity::Private,
            text: "Use OpenRouter fast models for web research.".into(),
            tags: vec!["research".into()],
            pin: true,
            ..Default::default()
        };
        let local_res = sample_resources(4.0, 32, vec![]);
        let routes = vec![
            codex_sub.clone(),
            claude_sub,
            Route::codex_api("openrouter/gemini-flash-fast".into()),
            Runtime::Antigravity.route(None),
        ];
        let plan = build_execution_plan(&PlannerInputs {
            current_route: codex_sub,
            current_model: None,
            has_existing_session: false,
            draft_hint: "quick web research on wayland protocols",
            local_host_id: "host-local",
            local_host_name: "yoga",
            local_routes: &routes,
            local_resources: Some(&local_res),
            subscription_usage: Some(&usage),
            peer_hosts: &[],
            routing_policies: &[policy],
            allow_local_only: true,
            sensitivity_cap: None,
            local_api_aliases: &BTreeSet::new(),
            now_secs: 1_800_000_000,
        });

        let sub_opt = plan
            .options
            .iter()
            .find(|o| o.preset == PlanPreset::CurrentSubscription)
            .unwrap();
        assert!(!sub_opt.billing_changes_from_current);
        assert_eq!(sub_opt.quota_remaining_pct, Some(12));
        assert!(!sub_opt.warnings.is_empty());

        let fast_opt = plan
            .options
            .iter()
            .find(|o| o.preset == PlanPreset::FastApi)
            .unwrap();
        assert!(fast_opt.billing_changes_from_current);
        assert!(
            fast_opt
                .tradeoff_badges
                .iter()
                .any(|b| b == "Billing change")
        );
        assert_eq!(fast_opt.policy_matches.len(), 1);

        // Antigravity is present on the host, and allow_local_only is true, yet LocalPrivate
        // MUST NOT recommend Antigravity or any cloud route!
        assert!(
            plan.options
                .iter()
                .all(|o| o.preset != PlanPreset::LocalPrivate)
        );
        assert!(
            plan.unavailable
                .iter()
                .any(|u| u.preset == PlanPreset::LocalPrivate)
        );
    }

    #[test]
    fn local_private_requires_local_only_ceiling_and_never_selects_antigravity() {
        let local_ollama = Runtime::Oxa.route(Some("ollama/qwen3-coder".into()));
        let agy = Runtime::Antigravity.route(None);
        let routes = vec![Route::CODEX_SUBSCRIPTION, agy, local_ollama.clone()];
        let verified_local = BTreeSet::from(["ollama/qwen3-coder".to_string()]);

        // Without OX_MEMORY_ALLOW_LOCAL_ONLY=1, LocalPrivate stays unavailable rather than downgrading privacy.
        let without_flag = build_execution_plan(&PlannerInputs {
            current_route: Route::CODEX_SUBSCRIPTION,
            current_model: None,
            has_existing_session: false,
            draft_hint: "",
            local_host_id: "host-a",
            local_host_name: "workstation",
            local_routes: &routes,
            local_resources: None,
            subscription_usage: None,
            peer_hosts: &[],
            routing_policies: &[],
            allow_local_only: false,
            sensitivity_cap: None,
            local_api_aliases: &verified_local,
            now_secs: 1_800_000_000,
        });
        assert!(
            without_flag
                .options
                .iter()
                .all(|o| o.preset != PlanPreset::LocalPrivate)
        );

        // With allow_local_only = true, LocalPrivate selects ollama/qwen3-coder with LocalOnly badge.
        let with_flag = build_execution_plan(&PlannerInputs {
            current_route: Route::CODEX_SUBSCRIPTION,
            current_model: None,
            has_existing_session: false,
            draft_hint: "confidential local audit",
            local_host_id: "host-a",
            local_host_name: "workstation",
            local_routes: &routes,
            local_resources: None,
            subscription_usage: None,
            peer_hosts: &[],
            routing_policies: &[],
            allow_local_only: true,
            sensitivity_cap: None,
            local_api_aliases: &verified_local,
            now_secs: 1_800_000_000,
        });
        let lp = with_flag
            .options
            .iter()
            .find(|o| o.preset == PlanPreset::LocalPrivate)
            .unwrap();
        assert_eq!(lp.route, local_ollama);
        assert_ne!(lp.route.runtime, Runtime::Antigravity);
        assert_eq!(lp.privacy_badge, PrivacyBadge::LocalOnly);
        assert!(lp.billing_changes_from_current);
        assert!(lp.tradeoff_badges.iter().any(|b| b == "Billing change"));
    }

    #[test]
    fn parallel_fleet_picks_least_loaded_eligible_peer_and_skips_by_name_hosts() {
        let busy_peer = PlannerHostCandidate {
            id: "peer-busy".into(),
            name: "busy-box".into(),
            is_local: false,
            online: true,
            has_project: true,
            may_launch: true,
            supports_move: true,
            routes_known: true,
            by_name_only: false,
            allow_local_only: false,
            routes: vec![Route::CODEX_SUBSCRIPTION],
            resources: Some(sample_resources(14.0, 8, vec![])),
            labels: vec![],
        };
        let quiet_gpu_peer = PlannerHostCandidate {
            id: "peer-gpu".into(),
            name: "studio-max".into(),
            is_local: false,
            online: true,
            has_project: true,
            may_launch: true,
            supports_move: true,
            routes_known: true,
            by_name_only: false,
            allow_local_only: false,
            routes: vec![Route::CODEX_SUBSCRIPTION],
            resources: Some(sample_resources(1.5, 56, vec!["Apple M3 Max".into()])),
            labels: vec!["gpu".into()],
        };
        let by_name_peer = PlannerHostCandidate {
            id: "peer-reserved".into(),
            name: "ios-rig".into(),
            is_local: false,
            online: true,
            has_project: true,
            may_launch: true,
            supports_move: true,
            routes_known: true,
            by_name_only: true,
            allow_local_only: false,
            routes: vec![Route::CODEX_SUBSCRIPTION],
            resources: Some(sample_resources(0.1, 64, vec![])),
            labels: vec![],
        };
        let plan = build_execution_plan(&PlannerInputs {
            current_route: Route::CODEX_SUBSCRIPTION,
            current_model: None,
            has_existing_session: true,
            draft_hint: "",
            local_host_id: "local",
            local_host_name: "laptop",
            local_routes: &[Route::CODEX_SUBSCRIPTION],
            local_resources: Some(&sample_resources(8.0, 16, vec![])),
            subscription_usage: None,
            peer_hosts: &[busy_peer, quiet_gpu_peer, by_name_peer],
            routing_policies: &[],
            allow_local_only: false,
            sensitivity_cap: None,
            local_api_aliases: &BTreeSet::new(),
            now_secs: 1_800_000_000,
        });
        let fleet = plan
            .options
            .iter()
            .find(|o| o.preset == PlanPreset::ParallelFleet)
            .unwrap();
        assert_eq!(fleet.host, "studio-max");
        assert_eq!(fleet.host_id.as_deref(), Some("peer-gpu"));
        assert!(fleet.remote_host);
        assert!(fleet.tradeoff_badges.iter().any(|b| b == "GPU host"));
    }

    #[test]
    fn ollama_prefix_pointed_at_cloud_url_is_not_local_private_while_loopback_endpoint_is() {
        assert!(is_local_inference_endpoint("http://127.0.0.1:11434"));
        assert!(is_local_inference_endpoint("http://127.0.0.1:11434/v1"));
        assert!(is_local_inference_endpoint("http://localhost:11434/v1"));
        assert!(is_local_inference_endpoint("http://[::1]:11434/v1"));
        assert!(is_local_inference_endpoint("unix:///tmp/ollama.sock"));
        assert!(is_local_inference_endpoint("unix:/var/run/llama.sock"));

        assert!(!is_local_inference_endpoint("https://api.example.com"));
        assert!(!is_local_inference_endpoint("https://api.example.com/v1"));
        assert!(!is_local_inference_endpoint(
            "http://127.0.0.1.evil.example.com:11434/v1"
        ));
        assert!(!is_local_inference_endpoint(
            "http://localhost.evil.example.com/v1"
        ));
        assert!(!is_local_inference_endpoint(
            "http://localhost@api.example.com/v1"
        ));

        let mut cloud_classifier = ProviderEndpointClassifier::default();
        cloud_classifier.record_provider("ollama", "https://api.example.com");
        let spoofed_ollama = Route::codex_api("ollama/foo".into());
        let routes = vec![Route::CODEX_SUBSCRIPTION, spoofed_ollama.clone()];
        let verified_cloud = cloud_classifier.verified_local_aliases(&routes);
        assert!(verified_cloud.is_empty());

        let cloud_plan = build_execution_plan(&PlannerInputs {
            current_route: Route::CODEX_SUBSCRIPTION,
            current_model: None,
            has_existing_session: false,
            draft_hint: "private audit",
            local_host_id: "host-a",
            local_host_name: "workstation",
            local_routes: &routes,
            local_resources: None,
            subscription_usage: None,
            peer_hosts: &[],
            routing_policies: &[],
            allow_local_only: true,
            sensitivity_cap: None,
            local_api_aliases: &verified_cloud,
            now_secs: 1_800_000_000,
        });
        assert!(
            cloud_plan
                .options
                .iter()
                .all(|o| o.preset != PlanPreset::LocalPrivate),
            "ollama/foo backed by https://api.example.com must NEVER be classified as LocalPrivate"
        );
        let fast_opt = cloud_plan
            .options
            .iter()
            .find(|o| o.preset == PlanPreset::FastApi)
            .unwrap();
        assert_eq!(fast_opt.route, spoofed_ollama);
        assert_eq!(fast_opt.privacy_badge, PrivacyBadge::Private);
        assert!(
            !fast_opt
                .tradeoff_badges
                .iter()
                .any(|b| b == "Zero cloud egress")
        );

        let mut loopback_classifier = ProviderEndpointClassifier::default();
        loopback_classifier.record_provider("custom-vllm", "http://127.0.0.1:11434");
        let loopback_route = Route::codex_api("custom-vllm/qwen2.5-coder".into());
        let loopback_routes = vec![Route::CODEX_SUBSCRIPTION, loopback_route.clone()];
        let verified_loopback = loopback_classifier.verified_local_aliases(&loopback_routes);
        assert!(verified_loopback.contains("custom-vllm/qwen2.5-coder"));

        let loopback_plan = build_execution_plan(&PlannerInputs {
            current_route: Route::CODEX_SUBSCRIPTION,
            current_model: None,
            has_existing_session: false,
            draft_hint: "private audit",
            local_host_id: "host-a",
            local_host_name: "workstation",
            local_routes: &loopback_routes,
            local_resources: None,
            subscription_usage: None,
            peer_hosts: &[],
            routing_policies: &[],
            allow_local_only: true,
            sensitivity_cap: None,
            local_api_aliases: &verified_loopback,
            now_secs: 1_800_000_000,
        });
        let local_opt = loopback_plan
            .options
            .iter()
            .find(|o| o.preset == PlanPreset::LocalPrivate)
            .expect("route pointed at http://127.0.0.1:11434 must be classified as LocalPrivate");
        assert_eq!(local_opt.route, loopback_route);
        assert_eq!(local_opt.privacy_badge, PrivacyBadge::LocalOnly);
        assert!(
            local_opt
                .tradeoff_badges
                .iter()
                .any(|b| b == "Zero cloud egress")
        );
    }

    #[test]
    fn historical_unavailable_session_route_is_preserved_as_baseline_without_being_recommended() {
        let historical_codex = Route::CODEX_SUBSCRIPTION;
        let available_claude = Runtime::Claude.route(None);
        let available_api = Runtime::Claude.route(Some("anthropic/claude-haiku-4-5".into()));
        let plan = build_execution_plan(&PlannerInputs {
            current_route: historical_codex.clone(),
            current_model: Some("gpt-5".into()),
            has_existing_session: true,
            draft_hint: "",
            local_host_id: "host-a",
            local_host_name: "workstation",
            local_routes: &[available_claude.clone(), available_api],
            local_resources: None,
            subscription_usage: None,
            peer_hosts: &[],
            routing_policies: &[],
            allow_local_only: false,
            sensitivity_cap: None,
            local_api_aliases: &BTreeSet::new(),
            now_secs: 1_800_000_000,
        });
        assert_eq!(plan.current_route, historical_codex);
        assert!(
            plan.options.iter().all(|o| o.route != historical_codex),
            "unavailable historical route must never be silently reinserted as a recommendation: {:?}",
            plan.options
        );
        let sub = plan
            .options
            .iter()
            .find(|o| o.preset == PlanPreset::CurrentSubscription)
            .unwrap();
        assert_eq!(sub.route, available_claude);
        assert!(sub.billing_changes_from_current);
    }

    #[test]
    fn is_local_inference_endpoint_handles_unicode_hostnames_without_panicking() {
        assert!(is_local_inference_endpoint("https://ü.localhost:11434"));
        assert!(is_local_inference_endpoint("https://aé.localhost"));
        assert!(is_local_inference_endpoint("http://İ.LOCALHOST:8080/v1"));
        assert!(is_local_inference_endpoint("http://日本語.localhost."));
        assert!(!is_local_inference_endpoint("https://日本語.example.com"));
        // Multi-byte UTF-8 boundary right at `len - ".localhost".len()` (previously panicked!):
        assert!(!is_local_inference_endpoint("https://ab日本語.c"));
        assert!(!is_local_inference_endpoint("https://a日本語.co:11434"));
        assert!(!is_local_inference_endpoint("https://.localhost"));
    }

    #[test]
    fn parallel_fleet_restricts_remote_candidates_to_exact_session_route_for_existing_sessions_only()
     {
        let api_only_route = Route::codex_api("openai/gpt-5-mini".into());
        let api_only_peer = PlannerHostCandidate {
            id: "peer-api-only".into(),
            name: "api-worker".into(),
            is_local: false,
            online: true,
            has_project: true,
            may_launch: true,
            supports_move: true,
            routes_known: true,
            by_name_only: false,
            allow_local_only: false,
            routes: vec![api_only_route.clone()],
            resources: Some(sample_resources(0.5, 60, vec!["RTX 4090".into()])),
            labels: vec![],
        };
        let sub_capable_peer = PlannerHostCandidate {
            id: "peer-sub".into(),
            name: "studio-sub".into(),
            is_local: false,
            online: true,
            has_project: true,
            may_launch: true,
            supports_move: true,
            routes_known: true,
            by_name_only: false,
            allow_local_only: false,
            routes: vec![api_only_route.clone(), Route::CODEX_SUBSCRIPTION],
            resources: Some(sample_resources(2.0, 48, vec![])),
            labels: vec![],
        };

        // 1. Existing Codex subscription session with ONLY an API-only peer:
        //    must NOT recommend `peer-api-only` as a remote move destination.
        let existing_with_api_only = build_execution_plan(&PlannerInputs {
            current_route: Route::CODEX_SUBSCRIPTION,
            current_model: None,
            has_existing_session: true,
            draft_hint: "",
            local_host_id: "local",
            local_host_name: "laptop",
            local_routes: &[Route::CODEX_SUBSCRIPTION],
            local_resources: Some(&sample_resources(8.0, 16, vec![])),
            subscription_usage: None,
            peer_hosts: std::slice::from_ref(&api_only_peer),
            routing_policies: &[],
            allow_local_only: false,
            sensitivity_cap: None,
            local_api_aliases: &BTreeSet::new(),
            now_secs: 1_800_000_000,
        });
        let local_fallback = existing_with_api_only
            .options
            .iter()
            .find(|o| o.preset == PlanPreset::ParallelFleet)
            .unwrap();
        assert!(
            !local_fallback.remote_host,
            "API-only peer must not be recommended as a ParallelFleet move target for a Codex subscription session"
        );
        assert_eq!(local_fallback.host_id.as_deref(), Some("local"));
        assert_eq!(local_fallback.route, Route::CODEX_SUBSCRIPTION);

        // 2. Existing Codex subscription session when a subscription-capable peer is also paired:
        //    `peer-sub` IS recommended (even though `peer-api-only` has lighter load) with exact route!
        let peers = [api_only_peer.clone(), sub_capable_peer];
        let existing_with_both = build_execution_plan(&PlannerInputs {
            current_route: Route::CODEX_SUBSCRIPTION,
            current_model: None,
            has_existing_session: true,
            draft_hint: "",
            local_host_id: "local",
            local_host_name: "laptop",
            local_routes: &[Route::CODEX_SUBSCRIPTION],
            local_resources: Some(&sample_resources(8.0, 16, vec![])),
            subscription_usage: None,
            peer_hosts: &peers,
            routing_policies: &[],
            allow_local_only: false,
            sensitivity_cap: None,
            local_api_aliases: &BTreeSet::new(),
            now_secs: 1_800_000_000,
        });
        let matched_remote = existing_with_both
            .options
            .iter()
            .find(|o| o.preset == PlanPreset::ParallelFleet)
            .unwrap();
        assert!(matched_remote.remote_host);
        assert_eq!(matched_remote.host_id.as_deref(), Some("peer-sub"));
        assert_eq!(matched_remote.route, Route::CODEX_SUBSCRIPTION);
        assert!(!matched_remote.billing_changes_from_current);

        // 3. Brand-new / unstarted draft (`has_existing_session == false`):
        //    `peer-api-only` REMAINS eligible so the user can start a fresh session on it!
        let new_draft_plan = build_execution_plan(&PlannerInputs {
            current_route: Route::CODEX_SUBSCRIPTION,
            current_model: None,
            has_existing_session: false,
            draft_hint: "",
            local_host_id: "local",
            local_host_name: "laptop",
            local_routes: &[Route::CODEX_SUBSCRIPTION],
            local_resources: Some(&sample_resources(8.0, 16, vec![])),
            subscription_usage: None,
            peer_hosts: std::slice::from_ref(&api_only_peer),
            routing_policies: &[],
            allow_local_only: false,
            sensitivity_cap: None,
            local_api_aliases: &BTreeSet::new(),
            now_secs: 1_800_000_000,
        });
        let draft_remote = new_draft_plan
            .options
            .iter()
            .find(|o| o.preset == PlanPreset::ParallelFleet)
            .unwrap();
        assert!(draft_remote.remote_host);
        assert_eq!(draft_remote.host_id.as_deref(), Some("peer-api-only"));
        assert_eq!(draft_remote.route, api_only_route);
        assert!(draft_remote.billing_changes_from_current);
    }
}
