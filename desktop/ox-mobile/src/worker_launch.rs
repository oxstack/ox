//! Build a typed worker launch and read only its correlated host result.

use crate::move_destinations::display_name;
use ox_desk_core::{
    host_protocol::Server,
    links::LinkEvent,
    modes::{Level, ModeRequest},
    origin::{WorkerMode, WorkerStart},
    runtime::{Billing, Route, Runtime},
};
use serde_json::Value;
use std::collections::HashSet;
use uuid::Uuid;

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

pub(crate) fn start(
    parent: &str,
    route: &Route,
    configured: &[Route],
    task: &str,
    mode: WorkerMode,
    permission: ModeRequest,
) -> Result<WorkerStart, String> {
    if !routes(configured).any(|offered| offered == route) {
        return Err("Choose a worker route offered by this host.".into());
    }
    build("parent".into(), parent, route, task, mode, permission)
}

fn build(
    host: String,
    parent: &str,
    route: &Route,
    task: &str,
    mode: WorkerMode,
    permission: ModeRequest,
) -> Result<WorkerStart, String> {
    let model = match &route.billing {
        Billing::Api(alias) => Some(alias.clone()),
        Billing::Subscription => None,
    };
    let start = WorkerStart {
        host: Some(host),
        needs: None,
        placement: None,
        parent: parent.to_owned(),
        runtime: route.runtime,
        model,
        checkout: None,
        mode,
        task: task.trim().to_owned(),
        write: None,
        permission: Some(permission),
        yolo_confirmed: false,
        max_minutes: None,
        subscription_model: None,
    };
    start.validate()?;
    Ok(start)
}

pub(crate) const INVENTORY_UNAVAILABLE: &str =
    "Could not check linked worker hosts. Check the connection and try again.";

pub(crate) struct Destination {
    pub id: Uuid,
    pub name: String,
    pub unavailable: Option<&'static str>,
    pub routes: Vec<Route>,
}

pub(crate) struct Inventory {
    pub destinations: Vec<Destination>,
    pub incomplete: bool,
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
                    _ => continue,
                };
                if runtimes.is_some_and(|items| items.iter().any(|item| item == runtime))
                    && (route != Route::CODEX_SUBSCRIPTION
                        || row["codex_subscription_workers"] == true)
                    && !eligible.contains(&route)
                {
                    eligible.push(route);
                }
            }
            let unavailable = match row["status"].as_str() {
                Some("needs_update") => Some("OX update needed"),
                Some("access_denied") => Some("Worker link denied"),
                Some("busy") => Some("Temporarily unavailable"),
                Some("unavailable") => Some("Offline or unreachable"),
                Some("online") if row["linked_read"] != true => Some("OX update needed"),
                Some("online") if row["grant"]["may_launch"] != true => {
                    Some("Worker launches are disabled")
                }
                Some("online")
                    if serde_json::from_value::<Level>(row["grant"]["ceiling"].clone())
                        .is_err() =>
                {
                    Some("Worker permissions are unknown")
                }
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
                unavailable,
                routes: eligible,
            });
        }
        destinations.retain(|row| !duplicates.contains(&row.id));
        Ok(Self {
            destinations,
            incomplete: value["warning"].is_string() || !duplicates.is_empty(),
        })
    }

    pub(crate) fn destination(&self, id: Uuid) -> Option<&Destination> {
        self.destinations
            .iter()
            .find(|row| row.id == id && row.unavailable.is_none())
    }
}

#[derive(Default)]
pub(crate) struct Review {
    request: Option<Uuid>,
    pub result: Option<Result<Inventory, String>>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Choice {
    pub snapshot: Uuid,
    pub host: Uuid,
    pub route: Route,
    pub mode: WorkerMode,
}

impl Review {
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

    pub(crate) fn start(
        &self,
        choice: &Choice,
        parent: &str,
        task: &str,
    ) -> Result<WorkerStart, String> {
        if !self
            .snapshot()
            .filter(|(id, _)| *id == choice.snapshot)
            .and_then(|(_, inventory)| inventory.destination(choice.host))
            .is_some_and(|row| row.routes.contains(&choice.route))
        {
            return Err("Check the linked host and choose an available model route.".into());
        }
        build(
            choice.host.to_string(),
            parent,
            &choice.route,
            task,
            choice.mode,
            ModeRequest::Level(Level::Read),
        )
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

pub(crate) fn reply(request: &str, destination: Option<Uuid>, event: &LinkEvent) -> Option<Reply> {
    match event {
        LinkEvent::Host(frame) => match frame.as_ref() {
            Server::WorkerReply { id, result, error } if id == request => {
                if let Some(error) = error {
                    return Some(if destination.is_some() && result.is_some() {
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
                if let Some(host) = destination {
                    return Some(
                        if result["status"] == "preparing"
                            && result["worker_host"]["id"] == host.to_string()
                        {
                            Reply::PreparingLinked
                        } else {
                            Reply::Unknown
                        },
                    );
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

    #[test]
    fn an_antigravity_parent_can_review_a_linked_worker_without_a_local_route() {
        let source = Runtime::Antigravity.route(None);
        let routes = std::slice::from_ref(&source);
        assert!(initial_placement(routes, Some(&source), false).is_none());
        assert!(matches!(
            initial_placement(routes, Some(&source), true),
            Some(Placement::Linked)
        ));

        let mut review = Review::default();
        let choice = Choice {
            snapshot: review.begin(),
            host: Uuid::parse_str(LINK).unwrap(),
            route: Runtime::Claude.route(Some("build/only".into())),
            mode: WorkerMode::Session,
        };
        assert!(review.start(&choice, "parent", "Review").is_err());
        assert!(review.finish(choice.snapshot, Ok(inventory(destination()))));
        let start = review.start(&choice, "parent", "Review").unwrap();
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
            Runtime::Antigravity.route(None),
            first.clone(),
            preferred.clone(),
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
                permission
            )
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
            host: Uuid::parse_str(LINK).unwrap(),
            route: Runtime::Claude.route(Some("build/only".into())),
            mode: WorkerMode::Session,
        };
        assert!(
            review
                .start(&choice, "current-parent", "Check the build")
                .is_err()
        );
        choice.snapshot = current;
        let start = review
            .start(&choice, "current-parent", " Check the build ")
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
        choice.host = Uuid::parse_str(OTHER).unwrap();
        assert!(
            review
                .start(&choice, "current-parent", "Check the build")
                .is_err()
        );
        choice.host = Uuid::parse_str(LINK).unwrap();
        choice.route = Runtime::Claude.route(Some("parent/only".into()));
        assert!(
            review
                .start(&choice, "current-parent", "Check the build")
                .is_err()
        );
    }

    #[test]
    fn preparing_requires_the_correlated_reply_for_the_reviewed_host() {
        let host = Some(Uuid::parse_str(LINK).unwrap());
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
}
