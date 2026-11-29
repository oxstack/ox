//! Build a typed worker launch and read only its correlated host result.

use ox_desk_core::{
    host_protocol::Server,
    links::LinkEvent,
    modes::ModeRequest,
    origin::{WorkerMode, WorkerStart},
    runtime::{Billing, Route},
};

pub(crate) fn routes(configured: &[Route]) -> impl Iterator<Item = &Route> {
    configured
        .iter()
        .filter(|route| route.runtime.supports_workers())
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
    let model = match &route.billing {
        Billing::Api(alias) => Some(alias.clone()),
        Billing::Subscription => None,
    };
    let start = WorkerStart {
        host: Some("parent".into()),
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

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    Accepted,
    NeedsApproval,
    Refused(String),
    Unknown,
}

pub(crate) fn reply(request: &str, event: &LinkEvent) -> Option<Reply> {
    match event {
        LinkEvent::Host(frame) => match frame.as_ref() {
            Server::WorkerReply { id, result, error } if id == request => {
                if let Some(error) = error {
                    return Some(Reply::Refused(error.clone()));
                }
                let Some(result) = result.as_ref().filter(|result| {
                    result["job_id"].as_u64().is_some_and(|job| job > 0)
                        && result["relation"] != "handoff"
                }) else {
                    return Some(Reply::Unknown);
                };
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
    use ox_desk_core::{modes::Level, runtime::Runtime};
    use serde_json::json;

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
        let event = |id: &str, result| {
            LinkEvent::Host(Box::new(Server::WorkerReply {
                id: id.into(),
                result: Some(result),
                error: None,
            }))
        };
        let launched = event("request", json!({"job_id": 4, "status": "running"}));
        assert_eq!(reply("different", &launched), None);
        assert_eq!(reply("request", &launched), Some(Reply::Accepted));
        assert_eq!(
            reply(
                "request",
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
                &event(
                    "request",
                    json!({"relation":"handoff", "job_id":4, "status":"running"})
                )
            ),
            Some(Reply::Unknown)
        );
    }
}
