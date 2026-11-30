//! Pure harness-first route selection model shared across OX Mobile screens
//! (`Choose a route`, `Continue in…`, `Start worker`, and project worker rules).
//!
//! Mirrors OX Desktop's two-step selection flow:
//! 1. Pick a **harness** (`Codex`, `Claude Code`, `Antigravity`).
//! 2. Pick **Subscription / Account** or **OX API**, with search, host-synced
//!    starred models, and provider grouping when API models are listed.

use ox_desk_core::{
    runtime::{Billing, Route, Runtime},
    slash::readable_model,
};
use std::collections::{BTreeMap, HashSet};

/// Number of non-starred API models displayed per page before "Show more".
pub(crate) const API_PAGE_SIZE: usize = 30;

/// Billing branch for the active harness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum BillingMode {
    #[default]
    Subscription,
    Api,
}

/// Interactive state for one route picker surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PickerState {
    pub(crate) runtime: Option<Runtime>,
    pub(crate) billing: BillingMode,
    pub(crate) provider: Option<String>,
    pub(crate) api_limit: usize,
}

impl Default for PickerState {
    fn default() -> Self {
        Self {
            runtime: None,
            billing: BillingMode::Subscription,
            provider: None,
            api_limit: API_PAGE_SIZE,
        }
    }
}

impl PickerState {
    /// Seed picker state from an existing or remembered route.
    pub(crate) fn from_route(route: Option<&Route>) -> Self {
        let mut state = Self::default();
        if let Some(route) = route {
            state.runtime = Some(route.runtime);
            state.billing = billing_mode(route);
            if let Billing::Api(alias) = &route.billing {
                let provider = provider_of(alias);
                if provider != "Other" {
                    // Keep All selected by default so users can browse across providers immediately.
                    let _ = provider;
                }
            }
        }
        state
    }

    /// Select a harness and reset the provider filter and pagination.
    pub(crate) fn select_runtime(&mut self, runtime: Runtime, routes: &[Route]) {
        if self.runtime != Some(runtime) {
            self.runtime = Some(runtime);
            self.provider = None;
            self.api_limit = API_PAGE_SIZE;
            if !has_billing(routes, runtime, self.billing) {
                self.billing = default_billing(routes, runtime);
            }
        }
    }

    /// Switch between Subscription and OX API for the active harness.
    pub(crate) fn select_billing(&mut self, billing: BillingMode) {
        if self.billing != billing {
            self.billing = billing;
            self.provider = None;
            self.api_limit = API_PAGE_SIZE;
        }
    }

    /// Filter API models to one provider prefix, or `None` for all providers.
    pub(crate) fn select_provider(&mut self, provider: Option<String>) {
        if self.provider != provider {
            self.provider = provider;
            self.api_limit = API_PAGE_SIZE;
        }
    }

    /// Reset pagination when the search query changes.
    pub(crate) fn on_query_changed(&mut self) {
        self.api_limit = API_PAGE_SIZE;
    }

    /// Expand the visible non-starred API model slice by one page.
    pub(crate) fn show_more(&mut self) {
        self.api_limit = self.api_limit.saturating_add(API_PAGE_SIZE);
    }

    /// Resolve the active harness against the currently offered routes.
    pub(crate) fn resolved_runtime(
        &self,
        routes: &[Route],
        preferred: Option<&Route>,
    ) -> Option<Runtime> {
        let available = runtimes(routes);
        if let Some(runtime) = self.runtime
            && available.contains(&runtime)
        {
            return Some(runtime);
        }
        if let Some(preferred) = preferred
            && available.contains(&preferred.runtime)
        {
            return Some(preferred.runtime);
        }
        available.into_iter().next()
    }

    /// Resolve the active billing mode against what `runtime` offers.
    pub(crate) fn resolved_billing(&self, routes: &[Route], runtime: Runtime) -> BillingMode {
        if has_billing(routes, runtime, self.billing) {
            self.billing
        } else {
            default_billing(routes, runtime)
        }
    }

    /// Resolve the active provider filter, clearing it if that provider is no
    /// longer present on `runtime`.
    pub(crate) fn resolved_provider<'a>(
        &'a self,
        routes: &[Route],
        runtime: Runtime,
    ) -> Option<&'a str> {
        let chosen = self.provider.as_deref()?;
        api_aliases(routes, runtime)
            .into_iter()
            .any(|alias| provider_of(alias) == chosen)
            .then_some(chosen)
    }
}

/// One API model entry ready to render in the picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApiItem {
    pub(crate) route: Route,
    pub(crate) alias: String,
    pub(crate) label: String,
    pub(crate) provider: String,
    pub(crate) starred: bool,
}

/// One provider heading and its visible API models.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProviderSection {
    pub(crate) provider: String,
    pub(crate) items: Vec<ApiItem>,
}

/// Filtered, star-prioritized, provider-grouped view of a harness's API routes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApiCatalogView {
    pub(crate) starred: Vec<ApiItem>,
    pub(crate) sections: Vec<ProviderSection>,
    pub(crate) total_api: usize,
    pub(crate) matched_count: usize,
    pub(crate) remaining: usize,
}

/// Canonical harness order matching OX Desktop (`Codex`, `Claude Code`, `Antigravity`, `OpenCode`).
const HARNESS_ORDER: [Runtime; 4] = [
    Runtime::Codex,
    Runtime::Claude,
    Runtime::Antigravity,
    Runtime::OpenCode,
];

/// Billing branch represented by `route`.
pub(crate) fn billing_mode(route: &Route) -> BillingMode {
    match route.billing {
        Billing::Subscription => BillingMode::Subscription,
        Billing::Api(_) => BillingMode::Api,
    }
}

/// Harnesses offered in `routes`, in canonical OX Desktop order.
pub(crate) fn runtimes(routes: &[Route]) -> Vec<Runtime> {
    HARNESS_ORDER
        .into_iter()
        .filter(|runtime| routes.iter().any(|route| route.runtime == *runtime))
        .collect()
}

/// The subscription / native account route for `runtime`, when offered.
pub(crate) fn subscription_route(routes: &[Route], runtime: Runtime) -> Option<Route> {
    routes
        .iter()
        .find(|route| route.runtime == runtime && route.billing == Billing::Subscription)
        .cloned()
}

/// Distinct API model aliases offered for `runtime`, in host order.
pub(crate) fn api_aliases(routes: &[Route], runtime: Runtime) -> Vec<&str> {
    let mut seen = HashSet::new();
    routes
        .iter()
        .filter(|route| route.runtime == runtime)
        .filter_map(|route| match &route.billing {
            Billing::Api(alias) if !alias.is_empty() && seen.insert(alias.as_str()) => {
                Some(alias.as_str())
            }
            _ => None,
        })
        .collect()
}

/// Whether `routes` offers at least one route for `(runtime, billing)`.
pub(crate) fn has_billing(routes: &[Route], runtime: Runtime, billing: BillingMode) -> bool {
    match billing {
        BillingMode::Subscription => subscription_route(routes, runtime).is_some(),
        BillingMode::Api => !api_aliases(routes, runtime).is_empty(),
    }
}

fn default_billing(routes: &[Route], runtime: Runtime) -> BillingMode {
    if has_billing(routes, runtime, BillingMode::Subscription) {
        BillingMode::Subscription
    } else {
        BillingMode::Api
    }
}

/// Short harness summary shown on harness tiles/cards.
pub(crate) fn runtime_summary(routes: &[Route], runtime: Runtime) -> String {
    if runtime == Runtime::Antigravity {
        return "Google ACP".into();
    }
    let has_sub = subscription_route(routes, runtime).is_some();
    let api_count = api_aliases(routes, runtime).len();
    match (has_sub, api_count) {
        (true, 0) => subscription_subtitle(runtime).into(),
        (true, n) => format!("Subscription · {n} API"),
        (false, 0) => "Unavailable".into(),
        (false, n) => format!("{n} API"),
    }
}

/// Subtitle for the subscription / native account choice on `runtime`.
pub(crate) fn subscription_subtitle(runtime: Runtime) -> &'static str {
    match runtime {
        Runtime::Codex => "Signed-in ChatGPT account on host",
        Runtime::Claude => "Signed-in Claude account on host",
        Runtime::Antigravity => "Signed-in Google account · Antigravity ACP",
        Runtime::OpenCode => "OX API",
    }
}

/// Provider prefix of an API alias (`"provider/model"` -> `"provider"`), or `"Other"`.
pub(crate) fn provider_of(alias: &str) -> &str {
    alias
        .split_once('/')
        .filter(|(provider, _)| !provider.is_empty())
        .map_or("Other", |(provider, _)| provider)
}

/// Distinct providers and model counts for `runtime`'s API aliases, sorted
/// alphabetically with `"Other"` last.
pub(crate) fn providers(routes: &[Route], runtime: Runtime) -> Vec<(String, usize)> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for alias in api_aliases(routes, runtime) {
        *counts.entry(provider_of(alias).to_owned()).or_insert(0) += 1;
    }
    let mut list: Vec<(String, usize)> = counts.into_iter().collect();
    list.sort_by(|(left, _), (right, _)| {
        (left == "Other", left.to_lowercase()).cmp(&(right == "Other", right.to_lowercase()))
    });
    list
}

/// Multi-word case-insensitive match against alias, readable model name, and provider.
pub(crate) fn matches_query(alias: &str, query: &str) -> bool {
    let query = query.trim();
    if query.is_empty() {
        return true;
    }
    let alias_lower = alias.to_lowercase();
    let label_lower = readable_model(alias).to_lowercase();
    let provider_lower = provider_of(alias).to_lowercase();
    query.split_whitespace().all(|token| {
        let needle = token.to_lowercase();
        alias_lower.contains(&needle)
            || label_lower.contains(&needle)
            || provider_lower.contains(&needle)
    })
}

/// Build the filtered, star-prioritized, provider-grouped API view for `runtime`.
pub(crate) fn api_catalog(
    routes: &[Route],
    runtime: Runtime,
    favorites: &[String],
    provider_filter: Option<&str>,
    query: &str,
    limit: usize,
) -> ApiCatalogView {
    let aliases = api_aliases(routes, runtime);
    let total_api = aliases.len();
    let available: HashSet<&str> = aliases.iter().copied().collect();

    let mut starred_set = HashSet::new();
    let mut starred = Vec::new();
    for fav in favorites {
        let alias = fav.as_str();
        if available.contains(alias)
            && starred_set.insert(alias)
            && provider_filter.is_none_or(|p| provider_of(alias) == p)
            && matches_query(alias, query)
        {
            starred.push(make_api_item(runtime, alias, true));
        }
    }

    let mut grouped: BTreeMap<String, Vec<ApiItem>> = BTreeMap::new();
    let mut total_other = 0usize;
    for alias in aliases {
        if starred_set.contains(alias) {
            continue;
        }
        if provider_filter.is_some_and(|p| provider_of(alias) != p) {
            continue;
        }
        if !matches_query(alias, query) {
            continue;
        }
        total_other += 1;
        grouped
            .entry(provider_of(alias).to_owned())
            .or_default()
            .push(make_api_item(runtime, alias, false));
    }

    let mut ordered_groups: Vec<(String, Vec<ApiItem>)> = grouped.into_iter().collect();
    ordered_groups.sort_by(|(left, _), (right, _)| {
        (left == "Other", left.to_lowercase()).cmp(&(right == "Other", right.to_lowercase()))
    });

    let cap = limit.max(1);
    let mut shown = 0usize;
    let mut sections = Vec::new();
    for (provider, mut items) in ordered_groups {
        if shown >= cap {
            break;
        }
        items.sort_by(|left, right| {
            left.label
                .to_lowercase()
                .cmp(&right.label.to_lowercase())
                .then_with(|| left.alias.cmp(&right.alias))
        });
        let take = (cap - shown).min(items.len());
        items.truncate(take);
        shown += items.len();
        if !items.is_empty() {
            sections.push(ProviderSection { provider, items });
        }
    }

    let matched_count = starred.len() + total_other;
    let remaining = total_other.saturating_sub(shown);
    ApiCatalogView {
        starred,
        sections,
        total_api,
        matched_count,
        remaining,
    }
}

fn make_api_item(runtime: Runtime, alias: &str, starred: bool) -> ApiItem {
    ApiItem {
        route: runtime.route(Some(alias.to_owned())),
        alias: alias.to_owned(),
        label: readable_model(alias),
        provider: provider_of(alias).to_owned(),
        starred,
    }
}

/// Concise two-part title/subtitle for displaying any `Route` cleanly on a
/// phone without overflowing narrow cards.
pub(crate) fn compact_route_parts(route: &Route) -> (String, String) {
    match &route.billing {
        Billing::Subscription => (route.label(), route.runtime.name().to_owned()),
        Billing::Api(alias) => {
            let provider = provider_of(alias);
            let subtitle = if provider == "Other" {
                format!("{} · OX API", route.runtime.name())
            } else {
                format!("{} · OX API · {provider}", route.runtime.name())
            };
            (readable_model(alias), subtitle)
        }
    }
}

/// Compact label for the active conversation's Model button, matching OX
/// Desktop's `<Runtime> · <Model>` route chip.
pub(crate) fn conversation_model_label(
    route: &Route,
    current_model_display: Option<&str>,
) -> String {
    let runtime = route.runtime.name();
    match current_model_display
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        Some(model) => format!("{runtime} · {model}"),
        None => match &route.billing {
            Billing::Subscription => runtime.to_owned(),
            Billing::Api(alias) => format!("{runtime} · {}", readable_model(alias)),
        },
    }
}

/// Case-insensitive multi-word match for in-conversation model choices.
pub(crate) fn matches_model_choice(id: &str, display: &str, query: &str) -> bool {
    let query = query.trim();
    if query.is_empty() {
        return true;
    }
    let id_lower = id.to_lowercase();
    let display_lower = display.to_lowercase();
    query.split_whitespace().all(|token| {
        let needle = token.to_lowercase();
        id_lower.contains(&needle) || display_lower.contains(&needle)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn large_catalog() -> Vec<Route> {
        let mut aliases = Vec::new();
        for i in 0..100 {
            aliases.push(format!("openrouter/model-{i:03}"));
        }
        for i in 0..100 {
            aliases.push(format!("anthropic/claude-variant-{i:03}"));
        }
        for i in 0..100 {
            aliases.push(format!("openai/gpt-variant-{i:03}"));
        }
        Runtime::routes(&aliases).collect()
    }

    #[test]
    fn antigravity_is_immediately_top_level_even_with_300_api_models_per_harness() {
        let routes = large_catalog();
        assert_eq!(routes.len(), 603);
        assert_eq!(
            runtimes(&routes),
            vec![Runtime::Codex, Runtime::Claude, Runtime::Antigravity]
        );
        assert_eq!(
            subscription_route(&routes, Runtime::Antigravity),
            Some(Runtime::Antigravity.route(None))
        );
        assert!(api_aliases(&routes, Runtime::Antigravity).is_empty());
        assert_eq!(runtime_summary(&routes, Runtime::Antigravity), "Google ACP");
        assert_eq!(
            runtime_summary(&routes, Runtime::Codex),
            "Subscription · 300 API"
        );
        assert_eq!(
            runtime_summary(&routes, Runtime::Claude),
            "Subscription · 300 API"
        );
    }

    #[test]
    fn selecting_antigravity_always_resolves_to_its_native_acp_route() {
        let routes = large_catalog();
        let mut state = PickerState::default();
        state.select_runtime(Runtime::Codex, &routes);
        state.select_billing(BillingMode::Api);
        state.select_provider(Some("openrouter".into()));
        assert_eq!(
            state.resolved_billing(&routes, Runtime::Codex),
            BillingMode::Api
        );

        state.select_runtime(Runtime::Antigravity, &routes);
        assert_eq!(
            state.resolved_runtime(&routes, None),
            Some(Runtime::Antigravity)
        );
        assert_eq!(
            state.resolved_billing(&routes, Runtime::Antigravity),
            BillingMode::Subscription
        );
        assert_eq!(state.provider, None);
    }

    #[test]
    fn api_only_harness_falls_back_to_api_mode() {
        let routes = vec![
            Runtime::Claude.route(Some("anthropic/claude-opus-4-5".into())),
            Runtime::Claude.route(Some("openai/gpt-5".into())),
        ];
        let state = PickerState::default();
        assert_eq!(state.resolved_runtime(&routes, None), Some(Runtime::Claude));
        assert_eq!(
            state.resolved_billing(&routes, Runtime::Claude),
            BillingMode::Api
        );
    }

    #[test]
    fn starred_models_appear_first_and_do_not_duplicate_in_provider_sections() {
        let routes = vec![
            Runtime::Codex.route(None),
            Runtime::Codex.route(Some("openai/gpt-5".into())),
            Runtime::Codex.route(Some("anthropic/claude-opus-4-5".into())),
            Runtime::Codex.route(Some("openrouter/gemini-4-argon".into())),
        ];
        let favorites = vec![
            "openrouter/gemini-4-argon".into(),
            "missing/not-offered".into(),
            "openai/gpt-5".into(),
        ];
        let view = api_catalog(&routes, Runtime::Codex, &favorites, None, "", API_PAGE_SIZE);
        assert_eq!(
            view.starred
                .iter()
                .map(|item| item.alias.as_str())
                .collect::<Vec<_>>(),
            vec!["openrouter/gemini-4-argon", "openai/gpt-5"]
        );
        assert_eq!(view.sections.len(), 1);
        assert_eq!(view.sections[0].provider, "anthropic");
        assert_eq!(view.sections[0].items.len(), 1);
        assert_eq!(view.sections[0].items[0].alias, "anthropic/claude-opus-4-5");
        assert_eq!(view.matched_count, 3);
        assert_eq!(view.remaining, 0);
    }

    #[test]
    fn search_filters_300_models_by_provider_alias_and_readable_words() {
        let routes = large_catalog();
        let view = api_catalog(
            &routes,
            Runtime::Claude,
            &[],
            None,
            "anthropic 042",
            API_PAGE_SIZE,
        );
        assert_eq!(view.matched_count, 1);
        assert_eq!(view.sections.len(), 1);
        assert_eq!(
            view.sections[0].items[0].alias,
            "anthropic/claude-variant-042"
        );
        assert_eq!(
            view.sections[0].items[0].route,
            Runtime::Claude.route(Some("anthropic/claude-variant-042".into()))
        );
    }

    #[test]
    fn pagination_bounds_large_catalog_and_show_more_expands_it() {
        let routes = large_catalog();
        let mut state = PickerState::default();
        let first = api_catalog(&routes, Runtime::Codex, &[], None, "", state.api_limit);
        let first_count: usize = first.sections.iter().map(|s| s.items.len()).sum();
        assert_eq!(first_count, API_PAGE_SIZE);
        assert_eq!(first.total_api, 300);
        assert_eq!(first.remaining, 300 - API_PAGE_SIZE);

        state.show_more();
        let second = api_catalog(&routes, Runtime::Codex, &[], None, "", state.api_limit);
        let second_count: usize = second.sections.iter().map(|s| s.items.len()).sum();
        assert_eq!(second_count, API_PAGE_SIZE * 2);
        assert_eq!(second.remaining, 300 - API_PAGE_SIZE * 2);
    }

    #[test]
    fn providers_list_counts_and_sorts_other_last() {
        let routes = vec![
            Runtime::Codex.route(Some("bare-alias".into())),
            Runtime::Codex.route(Some("openai/gpt-5".into())),
            Runtime::Codex.route(Some("anthropic/claude-sonnet".into())),
            Runtime::Codex.route(Some("anthropic/claude-opus".into())),
        ];
        assert_eq!(
            providers(&routes, Runtime::Codex),
            vec![
                ("anthropic".into(), 2),
                ("openai".into(), 1),
                ("Other".into(), 1),
            ]
        );
    }

    #[test]
    fn compact_route_and_conversation_model_labels_stay_consistent_with_desktop() {
        assert_eq!(
            compact_route_parts(&Runtime::Antigravity.route(None)),
            ("Google Antigravity".into(), "Antigravity".into())
        );
        assert_eq!(
            compact_route_parts(&Runtime::Claude.route(Some("openrouter/gemini-4-argon".into()))),
            (
                "Gemini 4 Argon".into(),
                "Claude Code · OX API · openrouter".into()
            )
        );
        assert_eq!(
            conversation_model_label(&Runtime::Codex.route(None), Some("gpt-5.4")),
            "Codex · gpt-5.4"
        );
        assert_eq!(
            conversation_model_label(&Runtime::Antigravity.route(None), None),
            "Antigravity"
        );
    }

    #[test]
    fn picker_state_seeds_from_route_and_resets_pagination_on_query_and_provider_changes() {
        let routes = large_catalog();
        let api_route = Runtime::Claude.route(Some("anthropic/claude-variant-010".into()));
        assert_eq!(billing_mode(&api_route), BillingMode::Api);
        assert_eq!(
            billing_mode(&Runtime::Antigravity.route(None)),
            BillingMode::Subscription
        );

        let mut state = PickerState::from_route(Some(&api_route));
        assert_eq!(state.resolved_runtime(&routes, None), Some(Runtime::Claude));
        assert_eq!(
            state.resolved_billing(&routes, Runtime::Claude),
            BillingMode::Api
        );
        state.select_provider(Some("anthropic".into()));
        assert_eq!(
            state.resolved_provider(&routes, Runtime::Claude),
            Some("anthropic")
        );
        state.show_more();
        assert_eq!(state.api_limit, API_PAGE_SIZE * 2);
        state.on_query_changed();
        assert_eq!(state.api_limit, API_PAGE_SIZE);

        state.select_provider(Some("missing-provider".into()));
        assert_eq!(state.resolved_provider(&routes, Runtime::Claude), None);
    }

    #[test]
    fn in_conversation_model_search_matches_id_and_display_tokens() {
        assert!(matches_model_choice(
            "anthropic/claude-opus-4-5",
            "Claude Opus 4.5",
            "opus 4.5"
        ));
        assert!(matches_model_choice(
            "openai/gpt-5.4",
            "GPT-5.4",
            "openai gpt"
        ));
        assert!(!matches_model_choice(
            "openai/gpt-5.4",
            "GPT-5.4",
            "anthropic"
        ));
    }
}
