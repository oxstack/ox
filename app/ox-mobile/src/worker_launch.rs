//! Build a typed worker launch and read only its correlated host result.

use crate::move_destinations::display_name;
use ox_desk_core::{
    host_protocol::{HostResources, Server},
    links::LinkEvent,
    modes::{Level, ModeRequest},
    origin::{WorkerMode, WorkerNeeds, WorkerStart},
    runtime::{Billing, Route, Runtime},
};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LaunchOptions {
    pub checkout: Option<PathBuf>,
    pub max_minutes: Option<u32>,
    pub subscription_model: Option<String>,
}

pub(crate) fn supports_subscription_model(route: &Route) -> bool {
    route.billing == Billing::Subscription
        && matches!(route.runtime, Runtime::Claude | Runtime::Antigravity)
}

impl LaunchOptions {
    pub(crate) fn parse(
        checkout: &str,
        max_minutes: &str,
        subscription_model: &str,
        route: &Route,
    ) -> Result<Self, String> {
        let checkout = checkout.trim();
        let checkout = (!checkout.is_empty()).then(|| PathBuf::from(checkout));
        let max_minutes = max_minutes.trim();
        let max_minutes = if max_minutes.is_empty() {
            None
        } else {
            let parsed = max_minutes
                .parse::<u32>()
                .ok()
                .filter(|&minutes| (1..=7 * 24 * 60).contains(&minutes))
                .ok_or_else(|| "Time limit must be between 1 and 10080 minutes.".to_owned())?;
            Some(parsed)
        };
        let subscription_model = subscription_model.trim();
        let subscription_model =
            if subscription_model.is_empty() || !supports_subscription_model(route) {
                None
            } else {
                Some(subscription_model.to_owned())
            };
        Ok(Self {
            checkout,
            max_minutes,
            subscription_model,
        })
    }

    pub(crate) fn apply(&self, start: &mut WorkerStart) -> Result<(), String> {
        start.checkout.clone_from(&self.checkout);
        start.max_minutes = self.max_minutes;
        start.subscription_model = if start.model.is_none()
            && matches!(start.runtime, Runtime::Claude | Runtime::Antigravity)
        {
            self.subscription_model.clone()
        } else {
            None
        };
        start.validate()
    }
}

pub(crate) fn routes(configured: &[Route]) -> impl Iterator<Item = &Route> {
    configured
        .iter()
        .filter(|route| route.runtime.supports_workers())
}

pub(crate) enum Placement<'a> {
    Local(&'a Route),
    Linked,
}

pub(crate) fn local_route<'a>(
    configured: &'a [Route],
    preferred: Option<&Route>,
) -> Option<&'a Route> {
    preferred
        .and_then(|preferred| routes(configured).find(|route| *route == preferred))
        .or_else(|| routes(configured).next())
}

pub(crate) fn initial_placement<'a>(
    configured: &'a [Route],
    preferred: Option<&Route>,
    linked: bool,
) -> Option<Placement<'a>> {
    local_route(configured, preferred)
        .map(Placement::Local)
        .or(linked.then_some(Placement::Linked))
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn start(
    parent: &str,
    route: &Route,
    configured: &[Route],
    task: &str,
    mode: WorkerMode,
    permission: ModeRequest,
    yolo_confirmed: bool,
) -> Result<WorkerStart, String> {
    start_with_options(
        parent,
        route,
        configured,
        task,
        mode,
        permission,
        yolo_confirmed,
        &LaunchOptions::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn start_with_options(
    parent: &str,
    route: &Route,
    configured: &[Route],
    task: &str,
    mode: WorkerMode,
    permission: ModeRequest,
    yolo_confirmed: bool,
    options: &LaunchOptions,
) -> Result<WorkerStart, String> {
    if !routes(configured).any(|offered| offered == route) {
        return Err("Choose a worker route offered by this host.".into());
    }
    let mut start = build(
        "parent".into(),
        None,
        parent,
        route,
        task,
        mode,
        permission,
        yolo_confirmed,
    )?;
    options.apply(&mut start)?;
    Ok(start)
}

#[allow(clippy::too_many_arguments)]
fn build(
    host: String,
    needs: Option<WorkerNeeds>,
    parent: &str,
    route: &Route,
    task: &str,
    mode: WorkerMode,
    permission: ModeRequest,
    yolo_confirmed: bool,
) -> Result<WorkerStart, String> {
    let model = match &route.billing {
        Billing::Api(alias) => Some(alias.clone()),
        Billing::Subscription => None,
    };
    let start = WorkerStart {
        host: Some(host),
        needs,
        placement: None,
        parent: parent.to_owned(),
        runtime: route.runtime,
        model,
        checkout: None,
        mode,
        task: task.trim().to_owned(),
        write: None,
        permission: Some(permission),
        yolo_confirmed: yolo_confirmed || permission == ModeRequest::Level(Level::Yolo),
        max_minutes: None,
        subscription_model: None,
    };
    start.validate()?;
    Ok(start)
}

pub(crate) const INVENTORY_UNAVAILABLE: &str =
    "Could not check linked worker hosts. Check the connection and try again.";

pub(crate) fn supports_hardware(capabilities: &[String]) -> bool {
    capabilities.iter().any(|cap| cap == "worker_exact_needs")
}

pub(crate) struct Destination {
    pub id: Uuid,
    pub name: String,
    pub unavailable: Option<&'static str>,
    pub routes: Vec<Route>,
    pub ceiling: Level,
    pub resources: Option<HostResources>,
    live_name: String,
    labels: Vec<String>,
}

impl Destination {
    pub(crate) fn matches_hardware(&self, needs: Option<&WorkerNeeds>) -> bool {
        needs.is_none_or(|needs| {
            self.resources.as_ref().is_some_and(|resources| {
                needs
                    .memory_gb
                    .is_none_or(|gb| resources.total_memory >= u64::from(gb) * 1_000_000_000)
                    && needs.cpus.is_none_or(|cpus| {
                        resources.cpus.is_some_and(|count| count >= cpus as usize)
                    })
                    && (!needs.gpu || !resources.gpus.is_empty())
                    && needs
                        .os
                        .as_ref()
                        .is_none_or(|os| resources.os.eq_ignore_ascii_case(os))
            })
        })
    }
}

pub(crate) struct Inventory {
    pub destinations: Vec<Destination>,
    pub incomplete: bool,
    pub named_placements: BTreeMap<String, String>,
    pub background_placement: Option<String>,
    parent_routes: Vec<Route>,
    pub(crate) parent_resources: Option<HostResources>,
    parent_os: Option<String>,
    parent_id: Option<Uuid>,
    parent_name: Option<String>,
    parent_labels: Vec<String>,
    placement_os: Option<String>,
}

impl Inventory {
    pub(crate) fn read(value: Value) -> Result<Self, String> {
        let rows = value["hosts"].as_array().ok_or(INVENTORY_UNAVAILABLE)?;
        let parent = rows.iter().find(|row| row["parent_host"] == true);
        let mut destinations = Vec::new();
        let mut seen = HashSet::new();
        let mut duplicates = HashSet::new();
        for row in rows.iter().filter(|row| row["parent_host"] == false) {
            let Some(raw_id) = row["host"]["id"].as_str() else {
                continue;
            };
            let Ok(id) = Uuid::parse_str(raw_id) else {
                continue;
            };
            if id.is_nil()
                || id.to_string() != raw_id
                || parent.is_some_and(|parent| parent["host"]["id"] == raw_id)
            {
                continue;
            }
            if !seen.insert(id) {
                duplicates.insert(id);
                continue;
            }
            let name = row["paired_name"]
                .as_str()
                .filter(|name| !name.trim().is_empty())
                .or_else(|| row["host"]["name"].as_str())
                .unwrap_or_default();
            let runtimes = row["runtimes"].as_array();
            let mut eligible: Vec<Route> = Vec::new();
            for route in row["routes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|route| serde_json::from_value::<Route>(route.clone()).ok())
            {
                let runtime = match route.runtime {
                    Runtime::Codex => "codex",
                    Runtime::Claude => "claude",
                    Runtime::Antigravity => "antigravity",
                    Runtime::OpenCode => "opencode",
                    Runtime::Oxa => continue,
                };
                if runtimes.is_some_and(|items| items.iter().any(|item| item == runtime))
                    && (route != Route::CODEX_SUBSCRIPTION
                        || row["codex_subscription_workers"] == true)
                    && (route.runtime != Runtime::OpenCode || route.is_api())
                    && !eligible.contains(&route)
                {
                    eligible.push(route);
                }
            }
            let ceiling = serde_json::from_value::<Level>(row["grant"]["ceiling"].clone()).ok();
            let unavailable = match row["status"].as_str() {
                Some("needs_update") => Some("OX update needed"),
                Some("access_denied") => Some("Worker link denied"),
                Some("busy") => Some("Temporarily unavailable"),
                Some("unavailable") => Some("Offline or unreachable"),
                Some("online") if row["linked_read"] != true => Some("OX update needed"),
                Some("online") if row["grant"]["may_launch"] != true => {
                    Some("Worker launches are disabled")
                }
                Some("online") if ceiling.is_none() => Some("Worker permissions are unknown"),
                Some("online") if row["has_project"] == false => Some("Checkout needed"),
                Some("online") if row["has_project"] != true => Some("Project match unknown"),
                Some("online") if row["routes_known"] != true => Some("Model routes are unknown"),
                Some("online") if eligible.is_empty() => Some("No supported worker routes"),
                Some("online") => None,
                _ => Some("Availability unknown"),
            };
            destinations.push(Destination {
                id,
                name: display_name(name),
                live_name: row["host"]["name"].as_str().unwrap_or_default().to_owned(),
                labels: serde_json::from_value(row["host"]["labels"].clone()).unwrap_or_default(),
                unavailable,
                routes: eligible,
                ceiling: ceiling.unwrap_or(Level::Read),
                resources: serde_json::from_value(row["host"]["resources"].clone()).ok(),
            });
        }
        destinations.retain(|row| !duplicates.contains(&row.id));
        Ok(Self {
            destinations,
            incomplete: value["warning"].is_string() || !duplicates.is_empty(),
            named_placements: serde_json::from_value(value["named_placements"].clone())
                .unwrap_or_default(),
            background_placement: value["background_placement"].as_str().map(str::to_owned),
            parent_routes: parent
                .and_then(|row| row["routes"].as_array())
                .into_iter()
                .flatten()
                .filter_map(|route| serde_json::from_value(route.clone()).ok())
                .collect(),
            parent_resources: parent
                .and_then(|row| serde_json::from_value(row["host"]["resources"].clone()).ok()),
            parent_os: parent
                .and_then(|row| row["host"]["resources"]["os"].as_str())
                .map(str::to_owned),
            parent_id: parent
                .and_then(|row| row["host"]["id"].as_str())
                .and_then(|id| Uuid::parse_str(id).ok()),
            parent_name: parent
                .and_then(|row| row["host"]["name"].as_str())
                .map(str::to_owned),
            parent_labels: parent
                .and_then(|row| serde_json::from_value(row["host"]["labels"].clone()).ok())
                .unwrap_or_default(),
            placement_os: value["project_placement"]["os"].as_str().map(str::to_owned),
        })
    }

    fn placement_matches_os(&self, os: Option<&str>) -> bool {
        self.placement_os
            .as_ref()
            .is_none_or(|required| os.is_some_and(|os| os.eq_ignore_ascii_case(required)))
    }

    fn placement_selector_matches(
        selector: &str,
        parent: bool,
        id: Option<Uuid>,
        names: &[&str],
        labels: &[String],
    ) -> bool {
        if let Some(label) = selector.strip_prefix("label:") {
            return labels.iter().any(|item| item.eq_ignore_ascii_case(label));
        }
        if let Ok(selected) = Uuid::parse_str(selector) {
            return id == Some(selected);
        }
        match selector {
            "auto" => true,
            "parent" => parent,
            _ => names.iter().any(|name| name.eq_ignore_ascii_case(selector)),
        }
    }

    fn placement_matches_parent(&self, selector: &str) -> bool {
        Self::placement_selector_matches(
            selector,
            true,
            self.parent_id,
            &[self.parent_name.as_deref().unwrap_or_default()],
            &self.parent_labels,
        ) && self.placement_matches_os(self.parent_os.as_deref())
    }

    fn placement_destinations<'a>(
        &'a self,
        selector: &'a str,
    ) -> impl Iterator<Item = &'a Destination> {
        self.destinations.iter().filter(move |row| {
            row.unavailable.is_none()
                && Self::placement_selector_matches(
                    selector,
                    false,
                    Some(row.id),
                    &[&row.name, &row.live_name],
                    &row.labels,
                )
                && self.placement_matches_os(
                    row.resources
                        .as_ref()
                        .map(|resources| resources.os.as_str()),
                )
        })
    }

    pub(crate) fn placement_routes(&self, rule: &str) -> Vec<Route> {
        let Some(selector) = self.named_placements.get(rule) else {
            return Vec::new();
        };
        let mut routes = Vec::new();
        if self.placement_matches_parent(selector) {
            routes.extend(
                self.parent_routes
                    .iter()
                    .filter(|route| route.runtime.supports_workers())
                    .cloned(),
            );
        }
        for row in self.placement_destinations(selector) {
            for route in &row.routes {
                if !routes.contains(route) {
                    routes.push(route.clone());
                }
            }
        }
        routes
    }

    pub(crate) fn choices(&self, target: &Target, needs: Option<&WorkerNeeds>) -> Vec<Route> {
        match target {
            Target::Host(id) => self
                .matching_destination(*id, needs)
                .map_or_else(Vec::new, |host| host.routes.clone()),
            Target::Placement(rule) if needs.is_none() => self.placement_routes(rule),
            Target::Placement(_) => Vec::new(),
        }
    }

    pub(crate) fn ceiling(
        &self,
        target: &Target,
        route: Option<&Route>,
        needs: Option<&WorkerNeeds>,
    ) -> Level {
        match target {
            Target::Host(id) => self
                .matching_destination(*id, needs)
                .filter(|host| route.is_none_or(|route| host.routes.contains(route)))
                .map_or(Level::Read, |host| host.ceiling),
            Target::Placement(rule) if needs.is_none() => {
                let Some(selector) = self.named_placements.get(rule) else {
                    return Level::Read;
                };
                let parent_offers = match route {
                    Some(route) => {
                        route.runtime.supports_workers() && self.parent_routes.contains(route)
                    }
                    None => self
                        .parent_routes
                        .iter()
                        .any(|route| route.runtime.supports_workers()),
                };
                if self.placement_matches_parent(selector) && parent_offers {
                    return Level::Yolo;
                }
                self.placement_destinations(selector)
                    .filter(|row| route.is_none_or(|route| row.routes.contains(route)))
                    .map(|row| row.ceiling)
                    .max()
                    .unwrap_or(Level::Read)
            }
            Target::Placement(_) => Level::Read,
        }
    }

    pub(crate) fn destination(&self, id: Uuid) -> Option<&Destination> {
        self.destinations
            .iter()
            .find(|row| row.id == id && row.unavailable.is_none())
    }

    pub(crate) fn matching_destination(
        &self,
        id: Uuid,
        needs: Option<&WorkerNeeds>,
    ) -> Option<&Destination> {
        self.destination(id)
            .filter(|row| row.matches_hardware(needs))
    }
}

#[derive(Default)]
pub(crate) struct Review {
    request: Option<Uuid>,
    pub result: Option<Result<Inventory, String>>,
    needs: Option<WorkerNeeds>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Target {
    Host(Uuid),
    Placement(String),
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Choice {
    pub snapshot: Uuid,
    pub target: Target,
    pub route: Route,
    pub permission: Level,
    pub mode: WorkerMode,
    pub needs: Option<WorkerNeeds>,
}

impl Review {
    pub(crate) fn clear_inventory(&mut self) {
        self.request = None;
        self.result = None;
    }

    pub(crate) fn needs(&self) -> Option<&WorkerNeeds> {
        self.needs.as_ref()
    }

    pub(crate) fn set_needs(&mut self, mut needs: WorkerNeeds) -> bool {
        needs.os = needs
            .os
            .take()
            .map(|os| os.trim().to_ascii_lowercase())
            .filter(|os| !os.is_empty());
        if needs.validate().is_err() {
            return false;
        }
        let needs = (needs != WorkerNeeds::default()).then_some(needs);
        if self.needs == needs {
            return false;
        }
        self.needs = needs;
        // Keep the inventory, but invalidate every control rendered for the previous requirements.
        if self.snapshot().is_some() {
            self.request = Some(Uuid::new_v4());
        }
        true
    }

    pub(crate) fn begin(&mut self) -> Uuid {
        let id = Uuid::new_v4();
        self.request = Some(id);
        self.result = None;
        id
    }

    pub(crate) fn loading(&self) -> bool {
        self.request.is_some() && self.result.is_none()
    }

    pub(crate) fn finish(&mut self, request: Uuid, result: Result<Inventory, String>) -> bool {
        if self.request != Some(request) || !self.loading() {
            return false;
        }
        self.result = Some(result);
        true
    }

    pub(crate) fn snapshot(&self) -> Option<(Uuid, &Inventory)> {
        Some((self.request?, self.result.as_ref()?.as_ref().ok()?))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn start(
        &self,
        choice: &Choice,
        parent: &str,
        task: &str,
        hardware_supported: bool,
    ) -> Result<WorkerStart, String> {
        self.start_with_options(
            choice,
            parent,
            task,
            hardware_supported,
            &LaunchOptions::default(),
        )
    }

    pub(crate) fn start_with_options(
        &self,
        choice: &Choice,
        parent: &str,
        task: &str,
        hardware_supported: bool,
        options: &LaunchOptions,
    ) -> Result<WorkerStart, String> {
        if self.needs.is_some() && !hardware_supported {
            return Err("Update the source host to launch with hardware requirements.".into());
        }
        let Some((_, inventory)) = self.snapshot().filter(|(id, _)| *id == choice.snapshot) else {
            return Err("Check the linked host and choose an available model route.".into());
        };
        if choice.needs != self.needs
            || !inventory
                .choices(&choice.target, self.needs())
                .contains(&choice.route)
        {
            return Err("Check the linked host and choose an available model route.".into());
        }
        let ceiling = inventory.ceiling(&choice.target, Some(&choice.route), self.needs());
        if choice.permission > ceiling {
            return Err(format!(
                "This link allows up to {} access for workers.",
                ceiling.label(choice.route.runtime)
            ));
        }
        let mut start = build(
            match &choice.target {
                Target::Host(host) => host.to_string(),
                Target::Placement(_) => "parent".into(),
            },
            choice.needs.clone(),
            parent,
            &choice.route,
            task,
            choice.mode,
            ModeRequest::Level(choice.permission),
            choice.permission == Level::Yolo,
        )?;
        if let Target::Placement(rule) = &choice.target {
            start.host = None;
            start.placement = Some(rule.clone());
        }
        options.apply(&mut start)?;
        Ok(start)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    Accepted,
    PreparingLinked,
    NeedsApproval,
    Refused(String),
    Unknown,
}

pub(crate) fn reply(request: &str, target: Option<&Target>, event: &LinkEvent) -> Option<Reply> {
    match event {
        LinkEvent::Host(frame) => match frame.as_ref() {
            Server::WorkerReply { id, result, error } if id == request => {
                if let Some(error) = error {
                    return Some(if target.is_some() && result.is_some() {
                        Reply::Unknown
                    } else {
                        Reply::Refused(error.clone())
                    });
                }
                let Some(result) = result.as_ref().filter(|result| {
                    result["job_id"].as_u64().is_some_and(|job| job > 0)
                        && result["relation"] != "handoff"
                }) else {
                    return Some(Reply::Unknown);
                };
                if let Some(target) = target {
                    let host = result["worker_host"]["id"]
                        .as_str()
                        .and_then(|id| Uuid::parse_str(id).ok());
                    let matches = match target {
                        Target::Host(expected) => host == Some(*expected),
                        Target::Placement(_) => host.is_some(),
                    };
                    if result["status"] == "preparing" && matches {
                        return Some(Reply::PreparingLinked);
                    }
                    if matches!(target, Target::Host(_)) || host.is_some() {
                        return Some(Reply::Unknown);
                    }
                }
                Some(match result["status"].as_str() {
                    Some("waiting_for_operator") => Reply::NeedsApproval,
                    Some("queued" | "running" | "completed") => Reply::Accepted,
                    _ => Reply::Unknown,
                })
            }
            Server::Error {
                id: Some(id),
                message,
            } if id == request => Some(Reply::Refused(message.clone())),
            _ => None,
        },
        LinkEvent::Closed { .. } => Some(Reply::Unknown),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::host_policy::HostPolicy;
    use serde_json::json;

    const LINK: &str = "4e211e03-2cb0-4329-ac84-ab231387d5f6";
    const OTHER: &str = "686279cf-8406-4bfc-859c-9e77910849c2";

    fn destination() -> Value {
        json!({
            "host":{"id":LINK,"name":"Live name"},
            "paired_name":"Build host",
            "parent_host":false,
            "status":"online",
            "grant":{"may_launch":true,"ceiling":"read"},
            "has_project":true,
            "linked_read":true,
            "runtimes":["codex","claude"],
            "routes_known":true,
            "routes":[
                Runtime::Claude.route(Some("build/only".into())),
                Runtime::Claude.route(None),
                Route::CODEX_SUBSCRIPTION,
                {"runtime":"future","billing":"subscription"}
            ]
        })
    }

    fn inventory(row: Value) -> Inventory {
        Inventory::read(json!({"hosts":[{"parent_host":true,"host":{"id":OTHER}}, row]})).unwrap()
    }

    fn resources() -> Value {
        json!({
            "os": "Linux", "arch": "x86_64", "gpus": ["fixture GPU"], "cpus": 8,
            "total_memory": 64_000_000_000u64, "available_memory": 1_000_000u64,
            "load_one_minute": 20.0, "running_workers": 5,
        })
    }

    #[test]
    fn parent_telemetry_does_not_change_placement_eligibility() {
        let parent = |telemetry| {
            Inventory::read(json!({
                "hosts": [{
                    "parent_host": true,
                    "host": {"id": OTHER, "resources": telemetry},
                    "routes": [Route::CODEX_SUBSCRIPTION],
                }],
                "named_placements": {"local": "parent"},
                "project_placement": {"os": "linux"}
            }))
            .unwrap()
        };
        let older = parent(json!({"os": "Linux"}));
        let current = parent(resources());

        assert!(older.parent_resources.is_none());
        assert!(current.parent_resources.is_some());
        assert_eq!(
            older.placement_routes("local"),
            vec![Route::CODEX_SUBSCRIPTION]
        );
        assert_eq!(
            current.placement_routes("local"),
            older.placement_routes("local")
        );
    }

    #[test]
    fn hardware_matching_uses_installed_capacity_and_each_requested_requirement() {
        let host = Uuid::parse_str(LINK).unwrap();
        let needs = WorkerNeeds {
            memory_gb: Some(64),
            cpus: Some(8),
            os: Some("linux".into()),
            gpu: true,
        };
        let mut row = destination();
        row["host"]["resources"] = resources();
        assert!(
            inventory(row.clone())
                .matching_destination(host, Some(&needs))
                .is_some()
        );
        for (key, value) in [
            ("total_memory", json!(63_999_999_999u64)),
            ("cpus", json!(7)),
            ("cpus", Value::Null),
            ("os", json!("macos")),
            ("gpus", json!([])),
        ] {
            let mut insufficient = row.clone();
            insufficient["host"]["resources"][key] = value;
            assert!(
                inventory(insufficient)
                    .matching_destination(host, Some(&needs))
                    .is_none(),
                "{key}"
            );
        }
        row["grant"]["may_launch"] = false.into();
        assert!(
            inventory(row)
                .matching_destination(host, Some(&needs))
                .is_none()
        );
    }

    #[test]
    fn missing_or_malformed_telemetry_only_filters_when_requirements_are_active() {
        let host = Uuid::parse_str(LINK).unwrap();
        let needs = WorkerNeeds {
            gpu: true,
            ..WorkerNeeds::default()
        };
        for telemetry in [Value::Null, json!({"os":"linux", "cpus": "eight"})] {
            let mut row = destination();
            row["host"]["resources"] = telemetry;
            let listing = inventory(row);
            assert!(listing.matching_destination(host, None).is_some());
            assert!(listing.matching_destination(host, Some(&needs)).is_none());
        }
    }

    #[test]
    fn hardware_changes_invalidate_review_without_reloading_and_bind_an_exact_read_launch() {
        let legacy = ["worker_placement".into()];
        let current = ["worker_placement".into(), "worker_exact_needs".into()];
        assert!(!supports_hardware(&legacy));
        assert!(supports_hardware(&current));
        let mut row = destination();
        row["host"]["resources"] = resources();
        let mut review = Review::default();
        let request = review.begin();
        assert!(review.finish(request, Ok(inventory(row.clone()))));
        let unfiltered = Choice {
            snapshot: request,
            target: Target::Host(Uuid::parse_str(LINK).unwrap()),
            permission: Level::Read,
            route: Runtime::Claude.route(Some("build/only".into())),
            mode: WorkerMode::Session,
            needs: None,
        };
        assert!(
            review
                .start(&unfiltered, "parent", "Inspect", false)
                .unwrap()
                .needs
                .is_none()
        );
        assert!(review.set_needs(WorkerNeeds {
            memory_gb: Some(64),
            cpus: Some(8),
            gpu: true,
            os: Some(" Linux ".into())
        }));
        assert!(!review.loading());
        assert!(!review.finish(request, Ok(inventory(row))));
        assert!(
            review
                .start(&unfiltered, "parent", "Inspect", true)
                .is_err()
        );
        let filtered = Choice {
            snapshot: review.snapshot().unwrap().0,
            needs: review.needs().cloned(),
            ..unfiltered.clone()
        };
        assert!(review.start(&filtered, "parent", "Inspect", false).is_err());
        let start = review
            .start(&filtered, "parent", " Inspect ", true)
            .unwrap();
        let wire = serde_json::to_value(start).unwrap();
        assert_eq!(wire["host"], LINK);
        assert_eq!(wire["runtime"], "claude");
        assert_eq!(wire["model"], "build/only");
        assert_eq!(wire["permission"], "read");
        assert_eq!(wire["task"], "Inspect");
        assert_eq!(
            wire["needs"],
            json!({"memory_gb":64,"cpus":8,"gpu":true,"os":"linux"})
        );
        assert!(review.set_needs(WorkerNeeds::default()));
        assert!(review.start(&filtered, "parent", "Inspect", true).is_err());
        assert!(
            review
                .start(&unfiltered, "parent", "Inspect", true)
                .is_err()
        );
        let current = Choice {
            snapshot: review.snapshot().unwrap().0,
            ..unfiltered
        };
        assert!(review.start(&current, "parent", "Inspect", false).is_ok());
        review.clear_inventory();
        assert!(review.start(&current, "parent", "Inspect", true).is_err());
    }

    #[test]
    fn an_antigravity_parent_can_launch_locally_and_review_a_linked_worker() {
        let source = Runtime::Antigravity.route(None);
        let routes = std::slice::from_ref(&source);
        assert!(matches!(
            initial_placement(routes, Some(&source), false),
            Some(Placement::Local(route)) if route == &source
        ));
        assert!(initial_placement(&[], Some(&source), false).is_none());
        assert!(matches!(
            initial_placement(&[], Some(&source), true),
            Some(Placement::Linked)
        ));

        let mut review = Review::default();
        let choice = Choice {
            snapshot: review.begin(),
            target: Target::Host(Uuid::parse_str(LINK).unwrap()),
            permission: Level::Read,
            route: Runtime::Claude.route(Some("build/only".into())),
            mode: WorkerMode::Session,
            needs: None,
        };
        assert!(review.start(&choice, "parent", "Review", false).is_err());
        assert!(review.finish(choice.snapshot, Ok(inventory(destination()))));
        let start = review.start(&choice, "parent", "Review", false).unwrap();
        assert_eq!(start.host.as_deref(), Some(LINK));
        assert_eq!(start.route(), choice.route);
        assert_eq!(start.permission, Some(ModeRequest::Level(Level::Read)));
        assert_eq!(start.parent, "parent");
    }

    #[test]
    fn the_local_route_stays_the_default_when_linked_placement_is_available() {
        let first = Route::CODEX_SUBSCRIPTION;
        let preferred = Runtime::Claude.route(None);
        let configured = [
            first.clone(),
            preferred.clone(),
            Runtime::OpenCode.route(Some("m".into())),
        ];
        assert!(matches!(
            initial_placement(&configured, Some(&preferred), true),
            Some(Placement::Local(route)) if route == &preferred
        ));
        assert!(matches!(
            initial_placement(&configured, None, true),
            Some(Placement::Local(route)) if route == &first
        ));
    }

    fn event(id: &str, result: Value) -> LinkEvent {
        LinkEvent::Host(Box::new(Server::WorkerReply {
            id: id.into(),
            result: Some(result),
            error: None,
        }))
    }

    #[test]
    fn a_local_worker_uses_its_exact_parent_and_host_supplied_route() {
        let route = Runtime::Claude.route(Some("fixture/model".into()));
        let permission = ModeRequest::Level(Level::Read);
        let start = start(
            "parent",
            &route,
            std::slice::from_ref(&route),
            " Review the output ",
            WorkerMode::Workflow,
            permission,
            false,
        )
        .unwrap();
        assert_eq!(start.parent, "parent");
        assert_eq!(start.route(), route);
        assert_eq!(start.task, "Review the output");
        assert_eq!(start.permission, Some(permission));
        assert_eq!(start.host.as_deref(), Some("parent"));
        assert!(start.checkout.is_none());
        assert!(!start.yolo_confirmed);
        assert!(
            super::start(
                "parent",
                &route,
                &[],
                "Review",
                WorkerMode::Session,
                permission,
                false,
            )
            .is_err()
        );
    }

    #[test]
    fn local_and_linked_workers_support_yolo_across_runtimes_within_link_ceiling() {
        for route in [
            Runtime::Codex.route(None),
            Runtime::Claude.route(None),
            Runtime::Antigravity.route(None),
            Runtime::OpenCode.route(Some("openai/gpt-5".into())),
        ] {
            let explicit = start(
                "parent",
                &route,
                std::slice::from_ref(&route),
                "run tests",
                WorkerMode::Session,
                ModeRequest::Level(Level::Yolo),
                false,
            )
            .unwrap();
            assert!(explicit.yolo_confirmed, "{route:?}");
            assert_eq!(explicit.permission, Some(ModeRequest::Level(Level::Yolo)));

            let inherited = start(
                "parent",
                &route,
                std::slice::from_ref(&route),
                "run tests",
                WorkerMode::Session,
                ModeRequest::Inherit,
                true,
            )
            .unwrap();
            assert!(inherited.yolo_confirmed, "{route:?}");
            assert_eq!(inherited.permission, Some(ModeRequest::Inherit));
        }

        // Linked worker: YOLO allowed when grant ceiling is yolo, refused when below yolo.
        let id = Uuid::parse_str(LINK).unwrap();
        let mut yolo_host = destination();
        yolo_host["grant"]["ceiling"] = "yolo".into();
        let mut review = Review::default();
        let snap = review.begin();
        assert!(review.finish(snap, Ok(inventory(yolo_host))));
        let choice = Choice {
            snapshot: snap,
            target: Target::Host(id),
            permission: Level::Yolo,
            route: Runtime::Claude.route(Some("build/only".into())),
            mode: WorkerMode::Session,
            needs: None,
        };
        let launched = review.start(&choice, "parent", "ship", false).unwrap();
        assert!(launched.yolo_confirmed);
        assert_eq!(launched.permission, Some(ModeRequest::Level(Level::Yolo)));

        // Lower link ceiling blocks YOLO cleanly.
        let mut write_host = destination();
        write_host["grant"]["ceiling"] = "write".into();
        let mut restricted = Review::default();
        let snap2 = restricted.begin();
        assert!(restricted.finish(snap2, Ok(inventory(write_host))));
        let over_limit = Choice {
            snapshot: snap2,
            ..choice
        };
        assert!(
            restricted
                .start(&over_limit, "parent", "ship", false)
                .is_err()
        );
    }

    #[test]
    fn accepts_the_exact_launch_reply_and_names_an_operator_wait() {
        let launched = event("request", json!({"job_id": 4, "status": "running"}));
        assert_eq!(reply("different", None, &launched), None);
        assert_eq!(reply("request", None, &launched), Some(Reply::Accepted));
        assert_eq!(
            reply(
                "request",
                None,
                &event(
                    "request",
                    json!({"job_id": 4, "status":"waiting_for_operator"})
                )
            ),
            Some(Reply::NeedsApproval)
        );
        assert_eq!(
            reply(
                "request",
                None,
                &event(
                    "request",
                    json!({"relation":"handoff", "job_id":4, "status":"running"})
                )
            ),
            Some(Reply::Unknown)
        );
    }

    #[test]
    fn inventory_only_offers_verified_project_links_and_exact_known_worker_routes() {
        let id = Uuid::parse_str(LINK).unwrap();
        let known = inventory(destination());
        let ready = known.destination(id).unwrap();
        assert_eq!(ready.name, "Build host");
        assert_eq!(
            ready.routes,
            [
                Runtime::Claude.route(Some("build/only".into())),
                Runtime::Claude.route(None)
            ]
        );

        let mut subscription = destination();
        subscription["codex_subscription_workers"] = true.into();
        subscription["runtimes"] = json!(["codex"]);
        assert_eq!(
            inventory(subscription).destination(id).unwrap().routes,
            [Route::CODEX_SUBSCRIPTION]
        );
        for (field, value, reason) in [
            ("status", json!("access_denied"), "Worker link denied"),
            ("status", json!("busy"), "Temporarily unavailable"),
            ("status", json!("unavailable"), "Offline or unreachable"),
            ("status", json!("needs_update"), "OX update needed"),
            ("linked_read", json!(false), "OX update needed"),
            ("has_project", json!(false), "Checkout needed"),
            ("has_project", Value::Null, "Project match unknown"),
            ("routes_known", json!(false), "Model routes are unknown"),
            (
                "runtimes",
                json!(["antigravity"]),
                "No supported worker routes",
            ),
            (
                "grant",
                json!({"may_launch":false}),
                "Worker launches are disabled",
            ),
            (
                "grant",
                json!({"may_launch":true}),
                "Worker permissions are unknown",
            ),
        ] {
            let mut row = destination();
            row[field] = value;
            let listing = inventory(row);
            assert_eq!(listing.destinations[0].unavailable, Some(reason));
            assert!(listing.destination(id).is_none());
        }
        let mut parent = destination();
        parent["host"]["id"] = OTHER.into();
        assert!(inventory(parent).destinations.is_empty());
        assert!(Inventory::read(json!({"hosts":null})).is_err());
    }

    #[test]
    fn conflicting_rows_never_offer_the_same_linked_host() {
        let mut offline = destination();
        offline["status"] = json!("unavailable");
        for hosts in [[destination(), offline.clone()], [offline, destination()]] {
            let listing = Inventory::read(json!({"hosts":hosts})).unwrap();
            assert!(listing.incomplete);
            assert!(listing.destinations.is_empty());
        }
    }

    #[test]
    fn latest_review_binds_the_exact_host_route_and_explicit_read_permission() {
        let mut review = Review::default();
        let discarded = review.begin();
        let current = review.begin();
        assert!(!review.finish(discarded, Ok(inventory(destination()))));
        let mut destination = destination();
        destination["grant"]["ceiling"] = "yolo".into();
        assert!(review.finish(current, Ok(inventory(destination))));
        let mut choice = Choice {
            snapshot: discarded,
            target: Target::Host(Uuid::parse_str(LINK).unwrap()),
            permission: Level::Read,
            route: Runtime::Claude.route(Some("build/only".into())),
            mode: WorkerMode::Session,
            needs: None,
        };
        assert!(
            review
                .start(&choice, "current-parent", "Check the build", false)
                .is_err()
        );
        choice.snapshot = current;
        let start = review
            .start(&choice, "current-parent", " Check the build ", false)
            .unwrap();
        assert_eq!(
            serde_json::to_value(&start).unwrap(),
            json!({
                "host":LINK,
                "parent":"current-parent",
                "runtime":"claude",
                "model":"build/only",
                "mode":"session",
                "task":"Check the build",
                "permission":"read",
                "write":null,
                "yolo_confirmed":false
            })
        );
        for ceiling in Level::ALL {
            let request = start.mode_request();
            let resolved =
                ox_desk_core::modes::resolve(Some(ceiling), request, start.runtime).unwrap();
            assert_eq!(
                HostPolicy::AlwaysYolo
                    .child_start(resolved, request, ceiling, start.runtime)
                    .level,
                Level::Read,
            );
        }
        choice.target = Target::Host(Uuid::parse_str(OTHER).unwrap());
        assert!(
            review
                .start(&choice, "current-parent", "Check the build", false)
                .is_err()
        );
        choice.target = Target::Host(Uuid::parse_str(LINK).unwrap());
        choice.route = Runtime::Claude.route(Some("parent/only".into()));
        assert!(
            review
                .start(&choice, "current-parent", "Check the build", false)
                .is_err()
        );
    }

    #[test]
    fn a_background_selection_keeps_the_named_rule_and_write_choice() {
        let snapshot = Uuid::new_v4();
        let mut server = destination();
        server["grant"]["ceiling"] = "write".into();
        server["host"]["labels"] = json!(["background"]);
        let list = Inventory::read(json!({
            "hosts": [server],
            "named_placements": {"background": "label:background"},
            "background_placement": "background"
        }))
        .unwrap();
        assert_eq!(list.background_placement.as_deref(), Some("background"));
        let route = Runtime::Claude.route(Some("build/only".into()));
        let choice = Choice {
            snapshot,
            target: Target::Placement("background".into()),
            route,
            permission: Level::Write,
            mode: WorkerMode::Session,
            needs: None,
        };
        let review = Review {
            request: Some(snapshot),
            result: Some(Ok(list)),
            needs: None,
        };
        let start = review
            .start(&choice, "parent", "Run the tests", false)
            .unwrap();
        assert_eq!(start.placement.as_deref(), Some("background"));
        assert!(start.host.is_none());
        assert_eq!(start.mode_request(), ModeRequest::Level(Level::Write));
        let prepared = event(
            "request",
            json!({"status":"preparing","job_id":4,"worker_host":{"id":LINK}}),
        );
        assert_eq!(
            reply("request", Some(&choice.target), &prepared),
            Some(Reply::PreparingLinked)
        );
    }

    #[test]
    fn placement_ceiling_only_counts_destinations_offering_the_selected_route() {
        let codex = Route::CODEX_SUBSCRIPTION;
        let claude = Runtime::Claude.route(None);
        let third = "2d6a1a4e-0a40-415e-b5a0-91463a5f51e4";

        // Auto placement: Codex-only parent + Claude-only linked host capped at Read.
        let mut claude_host = destination();
        claude_host["grant"]["ceiling"] = "read".into();
        claude_host["runtimes"] = json!(["claude"]);
        claude_host["routes"] = json!([claude]);

        let list = Inventory::read(json!({
            "hosts": [
                {
                    "parent_host": true,
                    "host": {"id": OTHER, "name": "Parent"},
                    "routes": [codex],
                },
                claude_host,
            ],
            "named_placements": {"auto": "auto"},
        }))
        .unwrap();

        let target = Target::Placement("auto".into());
        assert_eq!(list.ceiling(&target, Some(&claude), None), Level::Read);
        assert_eq!(list.ceiling(&target, Some(&codex), None), Level::Yolo);

        let offered_claude: Vec<Level> = Level::ALL
            .into_iter()
            .filter(|&level| {
                level == level.for_runtime(claude.runtime)
                    && level <= list.ceiling(&target, Some(&claude), None)
            })
            .collect();
        assert_eq!(offered_claude, vec![Level::Read]);

        let mut review = Review::default();
        let snapshot = review.begin();
        assert!(review.finish(snapshot, Ok(list)));

        let claude_yolo = Choice {
            snapshot,
            target: target.clone(),
            route: claude.clone(),
            permission: Level::Yolo,
            mode: WorkerMode::Session,
            needs: None,
        };
        assert!(
            review
                .start(&claude_yolo, "parent", "Inspect", false)
                .is_err()
        );

        let claude_read = Choice {
            permission: Level::Read,
            ..claude_yolo
        };
        let started_claude = review
            .start(&claude_read, "parent", "Inspect", false)
            .unwrap();
        assert_eq!(started_claude.placement.as_deref(), Some("auto"));
        assert_eq!(
            started_claude.permission,
            Some(ModeRequest::Level(Level::Read))
        );

        let codex_yolo = Choice {
            snapshot,
            target,
            route: codex.clone(),
            permission: Level::Yolo,
            mode: WorkerMode::Session,
            needs: None,
        };
        let started_codex = review.start(&codex_yolo, "parent", "Ship", false).unwrap();
        assert_eq!(started_codex.placement.as_deref(), Some("auto"));
        assert!(started_codex.yolo_confirmed);
        assert_eq!(
            started_codex.permission,
            Some(ModeRequest::Level(Level::Yolo))
        );

        // Label placement across linked hosts only: Codex host allows YOLO, Claude host caps at Write.
        let mut codex_linked = destination();
        codex_linked["host"]["id"] = third.into();
        codex_linked["host"]["labels"] = json!(["fleet"]);
        codex_linked["grant"]["ceiling"] = "yolo".into();
        codex_linked["codex_subscription_workers"] = true.into();
        codex_linked["runtimes"] = json!(["codex"]);
        codex_linked["routes"] = json!([codex]);

        let mut claude_linked = destination();
        claude_linked["host"]["labels"] = json!(["fleet"]);
        claude_linked["grant"]["ceiling"] = "write".into();
        claude_linked["runtimes"] = json!(["claude"]);
        claude_linked["routes"] = json!([claude]);

        let fleet = Inventory::read(json!({
            "hosts": [
                {"parent_host": true, "host": {"id": OTHER, "name": "Parent"}, "routes": [codex, claude]},
                codex_linked,
                claude_linked,
            ],
            "named_placements": {"fleet": "label:fleet"},
        }))
        .unwrap();

        let fleet_target = Target::Placement("fleet".into());
        assert_eq!(
            fleet.ceiling(&fleet_target, Some(&claude), None),
            Level::Write
        );
        assert_eq!(
            fleet.ceiling(&fleet_target, Some(&codex), None),
            Level::Yolo
        );

        let mut fleet_review = Review::default();
        let fleet_snap = fleet_review.begin();
        assert!(fleet_review.finish(fleet_snap, Ok(fleet)));

        let fleet_claude_yolo = Choice {
            snapshot: fleet_snap,
            target: fleet_target.clone(),
            route: claude.clone(),
            permission: Level::Yolo,
            mode: WorkerMode::Session,
            needs: None,
        };
        assert!(
            fleet_review
                .start(&fleet_claude_yolo, "parent", "Edit", false)
                .is_err()
        );
        let fleet_claude_write = Choice {
            permission: Level::Write,
            ..fleet_claude_yolo
        };
        assert!(
            fleet_review
                .start(&fleet_claude_write, "parent", "Edit", false)
                .is_ok()
        );
    }

    #[test]
    fn preparing_requires_the_correlated_reply_for_the_reviewed_host() {
        let target = Target::Host(Uuid::parse_str(LINK).unwrap());
        let host = Some(&target);
        let prepared = |id, job, host| {
            event(
                id,
                json!({"status":"preparing","job_id":job,"worker_host":{"id":host}}),
            )
        };
        assert_eq!(reply("request", host, &prepared("foreign", 4, LINK)), None);
        assert_eq!(
            reply("request", host, &prepared("request", 4, LINK)),
            Some(Reply::PreparingLinked)
        );
        assert_eq!(
            reply("request", host, &prepared("request", 4, OTHER)),
            Some(Reply::Unknown)
        );
        assert_eq!(
            reply("request", host, &prepared("request", 0, LINK)),
            Some(Reply::Unknown)
        );
        assert_eq!(
            reply("request", None, &prepared("request", 4, LINK)),
            Some(Reply::Unknown)
        );
        let frame = event(
            "request",
            json!({"job_id":4,"status":"running","worker_host":{"id":LINK}}),
        );
        assert_eq!(reply("request", host, &frame), Some(Reply::Unknown));
    }

    #[test]
    fn launch_options_validate_checkout_time_limit_and_subscription_model() {
        let claude = Runtime::Claude.route(None);
        let codex = Route::CODEX_SUBSCRIPTION;
        let api = Runtime::Claude.route(Some("openrouter/sonnet".into()));
        let configured = [claude.clone(), codex.clone(), api.clone()];

        let opts = LaunchOptions::parse(
            " /srv/repo/.worktrees/fix ",
            "120",
            "claude-sonnet-4-6",
            &claude,
        )
        .unwrap();
        let started = start_with_options(
            "parent",
            &claude,
            &configured,
            "Run checks",
            WorkerMode::Session,
            ModeRequest::Inherit,
            false,
            &opts,
        )
        .unwrap();
        assert_eq!(
            started.checkout.as_deref(),
            Some(std::path::Path::new("/srv/repo/.worktrees/fix"))
        );
        assert_eq!(started.max_minutes, Some(120));
        assert_eq!(
            started.subscription_model.as_deref(),
            Some("claude-sonnet-4-6")
        );

        for bad in ["0", "10081", "-1", "ten"] {
            assert!(LaunchOptions::parse("", bad, "", &claude).is_err());
        }
        assert_eq!(
            LaunchOptions::parse("", "10080", "", &claude)
                .unwrap()
                .max_minutes,
            Some(10080)
        );
        // Codex and API-billed routes drop subscription_model cleanly.
        assert_eq!(
            LaunchOptions::parse("", "45", "claude-sonnet-4-6", &codex)
                .unwrap()
                .subscription_model,
            None
        );
        assert_eq!(
            LaunchOptions::parse("", "45", "claude-sonnet-4-6", &api)
                .unwrap()
                .subscription_model,
            None
        );
        // Invalid subscription model ID fails validation on start.
        let bad_model = LaunchOptions::parse("", "", "bad model!", &claude).unwrap();
        assert!(
            start_with_options(
                "parent",
                &claude,
                &configured,
                "Run checks",
                WorkerMode::Session,
                ModeRequest::Inherit,
                false,
                &bad_model,
            )
            .is_err()
        );
    }
}
