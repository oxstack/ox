//! The worker rules of the projects around a parent session, as the engine applies them
//! to one launch. They are read from `projects.json` on every launch (kept in memory
//! until the file changes), so an edit applies to the next worker without a restart.
use crate::worker_placement::Overlay;
use ox_desk_core::{
    desktop_behavior::WorkerApprovals,
    host_protocol::{Project, ProjectResults, ProjectWorkers},
    modes::{Level, ModeRequest},
    projects as rules,
    runtime::Route,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

/// The rules that govern workers started from one parent session: for each setting, the
/// innermost project around the session that sets it.
#[derive(Clone, Debug)]
pub(crate) struct Governing {
    /// The innermost project around the session.
    pub id: String,
    pub name: String,
    pub workers: ProjectWorkers,
    /// The name of the project each setting came from, by setting name.
    pub from: BTreeMap<String, String>,
}

/// The rules for a session working in `cwd`, the parent session's working directory, or
/// None when no project around it sets any. A file OX cannot read is an error: a
/// guardrail the user set is never dropped silently.
pub(crate) fn governing(state_dir: &Path, cwd: &Path) -> Result<Option<Governing>, String> {
    let projects = crate::projects::read(state_dir).map_err(|e| e.to_string())?;
    Ok(of(&projects, cwd))
}

/// Resolves each setting through the projects around `cwd`, innermost first: a nested
/// project's value wins, and a setting it leaves out comes from the next project out.
/// Placement is resolved key by key. `yolo_grant: true` on any of them grants.
pub(crate) fn of(projects: &[Project], cwd: &Path) -> Option<Governing> {
    let mut owners = rules::owners(projects, cwd);
    if owners.is_empty()
        && let Ok(canonical) = cwd.canonicalize()
    {
        owners = rules::owners(projects, &canonical);
    }
    let innermost = owners.first()?;
    let mut merged = ProjectWorkers::default();
    let mut from = BTreeMap::new();
    let mut any = false;
    fn take<T: Clone>(
        slot: &mut Option<T>,
        value: &Option<T>,
        key: &str,
        name: &str,
        from: &mut BTreeMap<String, String>,
    ) {
        if slot.is_none() && value.is_some() {
            *slot = value.clone();
            from.insert(key.to_owned(), name.to_owned());
        }
    }
    for p in &owners {
        let Some(w) = &p.workers else { continue };
        any = true;
        let n = p.name.as_str();
        if let Some(placement) = &w.placement {
            let into = merged.placement.get_or_insert_with(Default::default);
            take(
                &mut into.default,
                &placement.default,
                "placement.default",
                n,
                &mut from,
            );
            take(&mut into.os, &placement.os, "placement.os", n, &mut from);
            for (rule, host) in &placement.named {
                if !into.named.contains_key(rule) {
                    into.named.insert(rule.clone(), host.clone());
                    from.insert(format!("placement.{rule}"), n.to_owned());
                }
            }
        }
        take(
            &mut merged.background_placement,
            &w.background_placement,
            "background_placement",
            n,
            &mut from,
        );
        take(&mut merged.results, &w.results, "results", n, &mut from);
        take(
            &mut merged.result_max_age_days,
            &w.result_max_age_days,
            "result_max_age_days",
            n,
            &mut from,
        );
        take(
            &mut merged.default_route,
            &w.default_route,
            "default_route",
            n,
            &mut from,
        );
        take(
            &mut merged.default_max_minutes,
            &w.default_max_minutes,
            "default_max_minutes",
            n,
            &mut from,
        );
        take(
            &mut merged.allowed_routes,
            &w.allowed_routes,
            "allowed_routes",
            n,
            &mut from,
        );
        take(
            &mut merged.max_permission,
            &w.max_permission,
            "max_permission",
            n,
            &mut from,
        );
        take(
            &mut merged.max_per_parent,
            &w.max_per_parent,
            "max_per_parent",
            n,
            &mut from,
        );
        take(
            &mut merged.approvals,
            &w.approvals,
            "approvals",
            n,
            &mut from,
        );
        take(
            &mut merged.parent_read_commands,
            &w.parent_read_commands,
            "parent_read_commands",
            n,
            &mut from,
        );
        if w.yolo_grant == Some(true) && merged.yolo_grant != Some(true) {
            merged.yolo_grant = Some(true);
            from.insert("yolo_grant".into(), n.to_owned());
        } else {
            take(
                &mut merged.yolo_grant,
                &w.yolo_grant,
                "yolo_grant",
                n,
                &mut from,
            );
        }
    }
    any.then(|| Governing {
        id: innermost.id.clone(),
        name: innermost.name.clone(),
        workers: merged,
        from,
    })
}

impl Governing {
    /// The project a setting came from, for messages.
    pub fn source(&self, key: &str) -> &str {
        self.from
            .get(key)
            .map_or(self.name.as_str(), String::as_str)
    }
    fn change(&self, key: &str) -> String {
        format!(
            "Change it in the project's worker rules, or run `ox host project workers {} unset {key}`.",
            shell_word(self.source(key))
        )
    }
    /// The project's placement keys, for `worker_placement::rule_with`.
    pub fn overlay(&self) -> Option<Overlay> {
        let p = self.workers.placement.as_ref()?;
        Some(Overlay {
            default: p.default.clone(),
            os: p.os.clone(),
            named: p.named.clone(),
        })
    }
    /// Refuses a route the project does not allow an agent to start.
    pub fn check_route(&self, route: &Route) -> Result<(), String> {
        let Some(allowed) = &self.workers.allowed_routes else {
            return Ok(());
        };
        if allowed.contains(route) {
            return Ok(());
        }
        Err(format!(
            "Project {} allows agents to start workers only on {}, not {}. Choose one of those routes. {}",
            self.source("allowed_routes"),
            allowed
                .iter()
                .map(rules::route_text)
                .collect::<Vec<_>>()
                .join(", "),
            rules::route_text(route),
            self.change("allowed_routes")
        ))
    }
    /// The most an agent's worker may get. Refuses an explicit request above it; an
    /// inherited mode is lowered to it by the caller.
    pub fn check_permission(&self, request: ModeRequest) -> Result<Option<Level>, String> {
        let Some(max) = self.workers.max_permission else {
            return Ok(None);
        };
        if let ModeRequest::Level(level) = request
            && level > max
        {
            return Err(format!(
                "Project {} lets agents start workers up to {}, so {} is refused. Request {} or lower, or omit the mode to inherit up to that. {}",
                self.source("max_permission"),
                max.name(),
                level.name(),
                max.name(),
                self.change("max_permission")
            ));
        }
        Ok(Some(max))
    }
    /// The per-parent cap and the sentence a refusal ends with.
    pub fn cap(&self) -> Option<(usize, String)> {
        self.workers.max_per_parent.map(|n| {
            (
                n as usize,
                format!(
                    "The limit is max_per_parent of project {}. {}",
                    self.source("max_per_parent"),
                    self.change("max_per_parent")
                ),
            )
        })
    }
    /// A request's own limit wins; without one the project's default applies.
    pub fn max_minutes(&self, requested: Option<u32>) -> Option<u32> {
        requested.or(self.workers.default_max_minutes)
    }
    pub fn approvals(&self) -> Option<WorkerApprovals> {
        self.workers.approvals
    }
    pub fn grants_yolo(&self) -> bool {
        self.workers.yolo_grant == Some(true)
    }
    /// Replaces the results destination and age the files chose, per key.
    pub fn results(&self, file: (&'static str, u32)) -> (&'static str, u32) {
        (
            self.workers.results.map_or(file.0, ProjectResults::name),
            self.workers.result_max_age_days.unwrap_or(file.1),
        )
    }
    /// What the agent is told with the worker hosts.
    pub fn report(&self) -> Value {
        let w = &self.workers;
        let mut out = json!({"project": self.name, "project_id": self.id});
        if self.from.values().any(|n| *n != self.name) {
            // Settings an enclosing project supplies name it.
            out["set_by"] = json!(self.from);
        }
        if let Some(r) = &w.default_route {
            out["default_route"] = json!(r);
            out["default_route_note"] =
                "Advice: use this route unless the task calls for another. Not enforced.".into();
        }
        if let Some(m) = w.default_max_minutes {
            out["default_max_minutes"] = m.into();
        }
        if let Some(r) = &w.allowed_routes {
            out["allowed_routes"] = json!(r);
        }
        if let Some(l) = w.max_permission {
            out["max_permission"] = l.name().into();
        }
        if let Some(n) = w.max_per_parent {
            out["max_per_parent"] = n.into();
        }
        if let Some(a) = w.approvals {
            out["approvals"] = json!(a);
        }
        if let Some(allow) = w.parent_read_commands {
            out["parent_read_commands"] = allow.into();
        }
        if let Some(rule) = &w.background_placement {
            out["background_placement"] = json!(rule);
        }
        if let Some(r) = w.results {
            out["results"] = r.name().into();
        }
        if let Some(d) = w.result_max_age_days {
            out["result_max_age_days"] = d.into();
        }
        out
    }
}

/// Keeps only the allowed routes in every host row of a `list_ox_hosts` answer.
pub(crate) fn filter_routes(list: &mut Value, allowed: &[Route]) {
    let Some(hosts) = list["hosts"].as_array_mut() else {
        return;
    };
    for host in hosts {
        if let Some(routes) = host.get_mut("routes").and_then(Value::as_array_mut) {
            routes.retain(|r| {
                serde_json::from_value::<Route>(r.clone()).is_ok_and(|r| allowed.contains(&r))
            });
        }
    }
}

fn shell_word(name: &str) -> String {
    if !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    {
        name.to_owned()
    } else {
        format!("'{}'", name.replace('\'', "'\\''"))
    }
}

/// Sets one setting by the name `ox host project workers` uses.
pub(crate) fn set(workers: &mut ProjectWorkers, key: &str, value: &str) -> Result<(), String> {
    let number = |what: &str| {
        value
            .trim()
            .parse::<u32>()
            .map_err(|_| format!("{key} needs {what}."))
    };
    let enumerated = |choices: &str| -> Result<String, String> {
        let v = value.trim().to_ascii_lowercase();
        if choices.split(',').any(|c| c == v) {
            Ok(v)
        } else {
            Err(format!(
                "{key} must be one of {}.",
                choices.replace(',', ", ")
            ))
        }
    };
    match key {
        "background_placement" => workers.background_placement = Some(value.to_owned()),
        "placement.default" => placement(workers).default = Some(value.to_owned()),
        "placement.os" => placement(workers).os = Some(value.to_owned()),
        "results" => {
            workers.results = Some(
                // `tailnet` is the earlier name of `direct`.
                serde_json::from_value(json!(if value == "tailnet" {
                    "direct".to_owned()
                } else {
                    enumerated("branch,ref,direct")?
                }))
                .map_err(|e| e.to_string())?,
            )
        }
        "result_max_age_days" => workers.result_max_age_days = Some(number("a number of days")?),
        "default_route" => workers.default_route = Some(rules::parse_route(value)?),
        "default_max_minutes" => workers.default_max_minutes = Some(number("a number of minutes")?),
        "allowed_routes" => {
            workers.allowed_routes = Some(
                value
                    .split(',')
                    .filter(|r| !r.trim().is_empty())
                    .map(rules::parse_route)
                    .collect::<Result<_, _>>()?,
            )
        }
        "max_permission" => {
            workers.max_permission = Some(
                serde_json::from_value(json!(enumerated("read,write,classifier,yolo")?))
                    .map_err(|e| e.to_string())?,
            )
        }
        "max_per_parent" => workers.max_per_parent = Some(number("a number of workers")?),
        "approvals" => {
            workers.approvals = Some(
                serde_json::from_value(json!(enumerated("parent,operator")?))
                    .map_err(|e| e.to_string())?,
            )
        }
        "parent_read_commands" => {
            workers.parent_read_commands = Some(enumerated("true,false")? == "true");
        }
        "yolo_grant" => workers.yolo_grant = Some(enumerated("true,false")? == "true"),
        _ => match key.strip_prefix("placement.") {
            Some(name) => {
                placement(workers)
                    .named
                    .insert(name.to_owned(), value.to_owned());
            }
            None => return Err(unknown(key)),
        },
    }
    Ok(())
}

/// Removes one setting, so the host behaves as it does without it.
pub(crate) fn unset(workers: &mut ProjectWorkers, key: &str) -> Result<(), String> {
    match key {
        "background_placement" => workers.background_placement = None,
        "placement" => workers.placement = None,
        "placement.default" => placement(workers).default = None,
        "placement.os" => placement(workers).os = None,
        "results" => workers.results = None,
        "result_max_age_days" => workers.result_max_age_days = None,
        "default_route" => workers.default_route = None,
        "default_max_minutes" => workers.default_max_minutes = None,
        "allowed_routes" => workers.allowed_routes = None,
        "max_permission" => workers.max_permission = None,
        "max_per_parent" => workers.max_per_parent = None,
        "approvals" => workers.approvals = None,
        "parent_read_commands" => workers.parent_read_commands = None,
        "yolo_grant" => workers.yolo_grant = None,
        _ => match key.strip_prefix("placement.") {
            Some(name) => {
                placement(workers).named.remove(name);
            }
            None => return Err(unknown(key)),
        },
    }
    if workers
        .placement
        .as_ref()
        .is_some_and(|p| *p == Default::default())
    {
        workers.placement = None;
    }
    Ok(())
}

fn placement(workers: &mut ProjectWorkers) -> &mut ox_desk_core::host_protocol::ProjectPlacement {
    workers.placement.get_or_insert_with(Default::default)
}

fn unknown(key: &str) -> String {
    format!(
        "{key} is not a worker setting. Use one of {}.",
        rules::WORKER_SETTINGS.join(", ")
    )
}

/// The settings as `ox host project workers PROJECT show` prints them.
pub(crate) fn show(workers: Option<&ProjectWorkers>) -> String {
    let Some(w) = workers.filter(|w| **w != ProjectWorkers::default()) else {
        return "No worker rules. Workers follow codeox.toml and the host's settings.\n".into();
    };
    let mut out = String::new();
    let mut line = |key: &str, value: String| out.push_str(&format!("{key} = {value}\n"));
    if let Some(p) = &w.placement {
        if let Some(v) = &p.default {
            line("placement.default", v.clone());
        }
        if let Some(v) = &p.os {
            line("placement.os", v.clone());
        }
        for (k, v) in &p.named {
            line(&format!("placement.{k}"), v.clone());
        }
    }
    if let Some(rule) = &w.background_placement {
        line("background_placement", rule.clone());
    }
    if let Some(r) = w.results {
        line("results", r.name().into());
    }
    if let Some(d) = w.result_max_age_days {
        line("result_max_age_days", d.to_string());
    }
    if let Some(r) = &w.default_route {
        line("default_route", rules::route_text(r));
    }
    if let Some(m) = w.default_max_minutes {
        line("default_max_minutes", m.to_string());
    }
    if let Some(r) = &w.allowed_routes {
        line(
            "allowed_routes",
            r.iter()
                .map(rules::route_text)
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    if let Some(l) = w.max_permission {
        line("max_permission", l.name().into());
    }
    if let Some(n) = w.max_per_parent {
        line("max_per_parent", n.to_string());
    }
    if let Some(a) = w.approvals {
        line(
            "approvals",
            match a {
                WorkerApprovals::Parent => "parent",
                WorkerApprovals::Operator => "operator",
            }
            .into(),
        );
    }
    if let Some(allow) = w.parent_read_commands {
        line("parent_read_commands", allow.to_string());
    }
    if let Some(g) = w.yolo_grant {
        line("yolo_grant", g.to_string());
    }
    for (k, v) in &w.extra {
        line(&format!("{k} (from a newer OX)"), v.to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker_placement::{RESULT_DEFAULTS, result_settings};

    fn rules(workers: Value) -> Governing {
        Governing {
            id: "p1".into(),
            name: "OX".into(),
            workers: serde_json::from_value(workers).unwrap(),
            from: BTreeMap::new(),
        }
    }

    #[test]
    fn results_layer_project_over_repository_over_global() {
        let doc = |text: &str| toml_edit::Document::parse(text.to_owned()).unwrap();
        let global = doc("[workers]\nresults = 'ref'\nresult_max_age_days = 9\n");
        let repo = doc("[workers]\nresults = 'tailnet'\n");
        let files = |repo: Option<&toml_edit::Document<String>>| {
            let defaults = result_settings(global.get("workers"), RESULT_DEFAULTS).unwrap();
            result_settings(repo.and_then(|d| d.get("workers")), defaults).unwrap()
        };
        assert_eq!(files(None), ("ref", 9));
        assert_eq!(files(Some(&repo)), ("direct", 9));
        assert_eq!(rules(json!({})).results(files(Some(&repo))), ("direct", 9));
        assert_eq!(
            rules(json!({"results": "branch"})).results(files(Some(&repo))),
            ("branch", 9)
        );
        assert_eq!(
            rules(json!({"result_max_age_days": 2})).results(files(None)),
            ("ref", 2)
        );
    }

    #[test]
    fn the_report_names_the_project_and_its_advice() {
        let r = rules(
            json!({"default_route": {"runtime": "codex", "billing": "subscription"}, "max_permission": "read"}),
        );
        let report = r.report();
        assert_eq!(report["project"], "OX");
        assert_eq!(report["default_route"]["runtime"], "codex");
        assert!(
            report["default_route_note"]
                .as_str()
                .unwrap()
                .contains("Not enforced")
        );
        assert_eq!(report["max_permission"], "read");
        assert!(
            r.check_route(&Route::CODEX_SUBSCRIPTION).is_ok(),
            "no route limit"
        );
        assert!(
            r.check_permission(ModeRequest::Level(Level::Write))
                .unwrap_err()
                .contains("ox host project workers OX unset max_permission")
        );
        assert_eq!(
            r.check_permission(ModeRequest::Inherit),
            Ok(Some(Level::Read))
        );
        assert_eq!(shell_word("My app"), "'My app'");
    }
}
