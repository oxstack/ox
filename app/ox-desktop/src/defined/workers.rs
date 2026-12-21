//! A project's worker rules as the editor holds them. Every field can be "not set", which
//! leaves today's behaviour in place, and differs from any explicit value.
use ox_desk_core::{
    desktop_behavior::WorkerApprovals,
    host_protocol::{ProjectPlacement, ProjectResults, ProjectWorkers},
    modes::Level,
    store::Route,
};
use std::collections::BTreeMap;

/// The YOLO grant's warning, worded as the YOLO section of `docs/configuration.md`.
pub(crate) const YOLO_WARNING: &str = "Only set it for projects whose agents you would let run without permission prompts. Their YOLO workers and handoffs then start without asking, and the session ledger records the project grant as what allowed them.";

/// Text fields are kept as typed until saving; a blank one is "not set".
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Form {
    pub placement_default: String,
    pub placement_os: String,
    /// `name=selector` pairs separated by commas.
    pub placement_named: String,
    pub background_placement: String,
    pub results: Option<ProjectResults>,
    pub result_max_age_days: String,
    pub default_route: Option<Route>,
    pub default_max_minutes: String,
    pub allowed_routes: Option<Vec<Route>>,
    pub max_permission: Option<Level>,
    pub max_per_parent: String,
    pub approvals: Option<WorkerApprovals>,
    pub parent_read_commands: Option<bool>,
    pub yolo_grant: Option<bool>,
}

fn number(value: Option<u32>) -> String {
    value.map(|n| n.to_string()).unwrap_or_default()
}

fn parse_number(label: &str, text: &str) -> Result<Option<u32>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    text.parse()
        .map(Some)
        .map_err(|_| format!("{label} must be a whole number, or blank for not set."))
}

fn text(value: &str) -> Option<String> {
    Some(value.trim().to_owned()).filter(|v| !v.is_empty())
}

impl Form {
    pub(crate) fn new(workers: Option<&ProjectWorkers>) -> Self {
        let Some(w) = workers else {
            return Self::default();
        };
        let placement = w.placement.clone().unwrap_or_default();
        Self {
            placement_default: placement.default.unwrap_or_default(),
            placement_os: placement.os.unwrap_or_default(),
            placement_named: placement
                .named
                .iter()
                .map(|(name, host)| format!("{name}={host}"))
                .collect::<Vec<_>>()
                .join(", "),
            background_placement: w.background_placement.clone().unwrap_or_default(),
            results: w.results,
            result_max_age_days: number(w.result_max_age_days),
            default_route: w.default_route.clone(),
            default_max_minutes: number(w.default_max_minutes),
            allowed_routes: w.allowed_routes.clone(),
            max_permission: w.max_permission,
            max_per_parent: number(w.max_per_parent),
            approvals: w.approvals,
            parent_read_commands: w.parent_read_commands,
            yolo_grant: w.yolo_grant,
        }
    }

    /// The whole rules object to send. It replaces the stored one, so it starts from `base`
    /// and keeps every field this form does not know.
    pub(crate) fn workers(&self, base: Option<&ProjectWorkers>) -> Result<ProjectWorkers, String> {
        let named = named(&self.placement_named)?;
        let placement = ProjectPlacement {
            default: text(&self.placement_default),
            os: text(&self.placement_os),
            named,
        };
        let base = base.cloned().unwrap_or_default();
        let placement = if placement == ProjectPlacement::default() {
            // An empty placement means the same as none; keep whichever was stored.
            base.placement.clone().filter(|p| *p == placement)
        } else {
            Some(placement)
        };
        let workers = ProjectWorkers {
            placement,
            background_placement: text(&self.background_placement),
            results: self.results,
            result_max_age_days: parse_number("Keep results for", &self.result_max_age_days)?,
            default_route: self.default_route.clone(),
            default_max_minutes: parse_number("The default time limit", &self.default_max_minutes)?,
            allowed_routes: self.allowed_routes.clone(),
            max_permission: self.max_permission,
            max_per_parent: parse_number("Workers per session", &self.max_per_parent)?,
            approvals: self.approvals,
            parent_read_commands: self.parent_read_commands,
            yolo_grant: self.yolo_grant,
            extra: base.extra,
        };
        ox_desk_core::projects::validate_workers(&workers)?;
        Ok(workers)
    }

    /// Turn the route limit on with every offered route, or off.
    pub(crate) fn limit_routes(&mut self, on: bool, offered: &[Route]) {
        self.allowed_routes = on.then(|| offered.to_vec());
    }

    pub(crate) fn toggle_allowed(&mut self, route: &Route) {
        if let Some(routes) = &mut self.allowed_routes {
            if let Some(i) = routes.iter().position(|r| r == route) {
                routes.remove(i);
            } else {
                routes.push(route.clone());
            }
        }
    }
}

fn named(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut named = BTreeMap::new();
    for pair in text.split(',').filter(|p| !p.trim().is_empty()) {
        let Some((name, host)) = pair.split_once('=') else {
            return Err("Write each placement rule as name=host, separated by commas.".into());
        };
        named.insert(name.trim().to_owned(), host.trim().to_owned());
    }
    Ok(named)
}

impl Form {
    /// The rules to send: the host's current rules with only what this person changed
    /// since `opened` applied, field by field and placement rule by rule. Another
    /// device's change to any other rule, and fields this client does not know, stay.
    pub(crate) fn rebase(
        &self,
        opened: &Form,
        fresh: Option<&ProjectWorkers>,
    ) -> Result<ProjectWorkers, String> {
        let mut next = Form::new(fresh);
        macro_rules! changed {
            ($($field:ident),*) => {$(
                if self.$field != opened.$field {
                    next.$field = self.$field.clone();
                }
            )*};
        }
        changed!(
            placement_default,
            placement_os,
            background_placement,
            results,
            result_max_age_days,
            default_route,
            default_max_minutes,
            allowed_routes,
            max_permission,
            max_per_parent,
            approvals,
            parent_read_commands,
            yolo_grant
        );
        let (mine, before) = (
            named(&self.placement_named)?,
            named(&opened.placement_named)?,
        );
        if mine != before {
            let mut rules = named(&next.placement_named)?;
            for key in before.keys().filter(|k| !mine.contains_key(*k)) {
                rules.remove(key);
            }
            for (key, host) in &mine {
                if before.get(key) != Some(host) {
                    rules.insert(key.clone(), host.clone());
                }
            }
            next.placement_named = rules
                .iter()
                .map(|(name, host)| format!("{name}={host}"))
                .collect::<Vec<_>>()
                .join(", ");
        }
        next.workers(fresh)
    }
}

/// The routes the host offers that can run workers.
pub(crate) fn worker_routes(routes: &[Route]) -> Vec<Route> {
    routes
        .iter()
        .filter(|r| r.runtime.supports_workers())
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_untouched_form_saves_the_rules_it_was_given_unknown_fields_included() {
        let stored: ProjectWorkers = serde_json::from_value(serde_json::json!({
            "placement": {"default": "label:big", "named": {"gpu": "studio"}},
            "results": "direct",
            "default_max_minutes": 90,
            "allowed_routes": [{"runtime": "codex", "billing": "subscription"}],
            "max_permission": "write",
            "approvals": "operator",
            "yolo_grant": false,
            "from_a_newer_client": {"keep": true}
        }))
        .unwrap();
        let form = Form::new(Some(&stored));
        assert_eq!(form.placement_named, "gpu=studio");
        assert_eq!(form.workers(Some(&stored)), Ok(stored.clone()));
        // Not set stays distinct from an explicit value: false is kept, absent stays absent.
        assert_eq!(form.yolo_grant, Some(false));
        assert_eq!(form.max_per_parent, "");
        // Clearing a field removes only that field.
        let mut cleared = form.clone();
        cleared.approvals = None;
        cleared.default_max_minutes = " ".into();
        let saved = cleared.workers(Some(&stored)).unwrap();
        assert_eq!(saved.approvals, None);
        assert_eq!(saved.default_max_minutes, None);
        assert_eq!(saved.extra, stored.extra);
        assert_eq!(saved.results, stored.results);
    }

    #[test]
    fn a_retry_keeps_another_devices_rule_changes() {
        let opened_rules = ProjectWorkers {
            placement: Some(ProjectPlacement {
                named: [("gpu".to_owned(), "studio".to_owned())].into(),
                ..Default::default()
            }),
            approvals: Some(WorkerApprovals::Operator),
            ..Default::default()
        };
        let opened = Form::new(Some(&opened_rules));
        // This editor sets a default route, clears approvals and adds a placement rule.
        let mut mine = opened.clone();
        mine.default_route = Some(Route::CODEX_SUBSCRIPTION);
        mine.approvals = None;
        mine.placement_named = "gpu=studio, big=label:big".into();
        // Meanwhile the phone set workers per session, moved gpu and added a field this
        // client does not know.
        let mut fresh: ProjectWorkers = serde_json::from_value(serde_json::json!({
            "placement": {"named": {"gpu": "mini"}},
            "approvals": "operator",
            "max_per_parent": 2,
            "from_a_newer_client": 1
        }))
        .unwrap();
        let sent = mine.rebase(&opened, Some(&fresh)).unwrap();
        assert_eq!(sent.default_route, Some(Route::CODEX_SUBSCRIPTION));
        assert_eq!(sent.max_per_parent, Some(2));
        assert_eq!(sent.approvals, None);
        let named = &sent.placement.as_ref().unwrap().named;
        assert_eq!(
            (named["gpu"].as_str(), named["big"].as_str()),
            ("mini", "label:big")
        );
        assert_eq!(sent.extra, fresh.extra);
        // With nothing changed elsewhere, the result is what the form says.
        fresh = opened_rules.clone();
        assert_eq!(
            mine.rebase(&opened, Some(&fresh)),
            mine.workers(Some(&fresh))
        );
    }

    #[test]
    fn a_new_form_sets_nothing_and_bad_values_are_named() {
        assert_eq!(Form::new(None).workers(None), Ok(ProjectWorkers::default()));
        let form = Form {
            default_max_minutes: "ten".into(),
            ..Form::default()
        };
        assert_eq!(
            form.workers(None),
            Err("The default time limit must be a whole number, or blank for not set.".into())
        );
        let form = Form {
            max_per_parent: "0".into(),
            ..Form::default()
        };
        assert!(
            form.workers(None)
                .unwrap_err()
                .contains("at least one worker")
        );
        let form = Form {
            placement_named: "gpu".into(),
            ..Form::default()
        };
        assert!(form.workers(None).is_err());
        let mut form = Form::default();
        let offered = [Route::CODEX_SUBSCRIPTION];
        form.limit_routes(true, &offered);
        form.toggle_allowed(&offered[0]);
        assert!(
            form.workers(None)
                .unwrap_err()
                .contains("Allow at least one route")
        );
        form.toggle_allowed(&offered[0]);
        assert_eq!(
            form.workers(None).unwrap().allowed_routes,
            Some(offered.to_vec())
        );
        form.limit_routes(false, &offered);
        assert_eq!(form.workers(None).unwrap().allowed_routes, None);
    }
}
