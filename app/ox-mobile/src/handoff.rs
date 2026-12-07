//! The native "Continue in…" form's checks, kept apart from the GPUI screen so
//! they can be tested on the host.
//!
//! The form starts the same typed `Action::StartHandoff(HandoffStart)` the
//! desktop sheet and the web phone send. The destination is one of the host's
//! configured routes from the signed directory, never a route the phone invents,
//! and the operator can choose any supported permission mode including YOLO.

use ox_desk_core::{
    handoff::HandoffStart,
    host_protocol::{Scope, Server},
    links::LinkEvent,
    modes::{Level, ModeRequest},
    runtime::{Billing, Route, Runtime},
};

/// The exact source an open form belongs to. A form may only act while the
/// phone still shows this scope, thread and paired host.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Binding {
    pub scope: Scope,
    pub thread: String,
    pub origin: String,
}

impl Binding {
    pub(crate) fn is_current(
        &self,
        scope: Option<&Scope>,
        thread: Option<&str>,
        origin: &str,
    ) -> bool {
        origin == self.origin && scope == Some(&self.scope) && thread == Some(self.thread.as_str())
    }
}

/// OpenCode runs only on an API model, so a route without one is not offered.
pub(crate) fn supported_routes(routes: &[Route]) -> impl Iterator<Item = &Route> {
    routes
        .iter()
        .filter(|route| route.runtime != Runtime::OpenCode || route.is_api())
}

/// The route the form starts on: the source's own exact route when the host
/// still configures it, then another route of the same runtime, then the first
/// supported route.
pub(crate) fn default_route(scope: &Scope, routes: &[Route]) -> Option<Route> {
    supported_routes(routes)
        .find(|route| **route == scope.route)
        .or_else(|| supported_routes(routes).find(|route| route.runtime == scope.route.runtime))
        .or_else(|| supported_routes(routes).next())
        .cloned()
}

/// Build the start request from the form. Confirms YOLO when the operator
/// explicitly picks YOLO or hands off an active YOLO session without downgrading.
pub(crate) fn start(
    binding: &Binding,
    route: &Route,
    routes: &[Route],
    request: &str,
    mode: ModeRequest,
    source_is_yolo: bool,
) -> Result<HandoffStart, String> {
    if !routes.iter().any(|configured| configured == route) {
        return Err(
            "That model is no longer configured on this host. Choose another route.".into(),
        );
    }
    let yolo_confirmed =
        mode == ModeRequest::Level(Level::Yolo) || (mode == ModeRequest::Inherit && source_is_yolo);
    let start = HandoffStart {
        host: None,
        source: binding.thread.clone(),
        runtime: route.runtime,
        model: model_of(route),
        mode,
        request: request.trim().to_owned(),
        yolo_confirmed,
    };
    start.validate()?;
    Ok(start)
}

/// The wire model: an API alias, or none for the runtime's native account.
fn model_of(route: &Route) -> Option<String> {
    match &route.billing {
        Billing::Api(alias) => Some(alias.clone()),
        Billing::Subscription => None,
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Reply {
    Started(String),
    Refused(String),
    Unknown,
}

/// Read a reply only for this operation on the same signed subscription.
/// An acknowledgment confirms receipt, while a matching WorkerReply carries
/// the handoff result.
pub(crate) fn reply(request: &str, event: &LinkEvent) -> Option<Reply> {
    match event {
        LinkEvent::Host(frame) => match frame.as_ref() {
            Server::WorkerReply { id, result, error } if id == request => {
                if let Some(error) = error {
                    return Some(Reply::Refused(error.clone()));
                }
                let target = result.as_ref().and_then(|result| {
                    if result["relation"] != "handoff" || result["session"].as_str()?.is_empty() {
                        return None;
                    }
                    serde_json::from_value::<Scope>(result["scope"].clone()).ok()
                });
                Some(target.map_or(Reply::Unknown, |scope| Reply::Started(scope.route.label())))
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
    use std::path::PathBuf;

    fn scope(runtime: Runtime, alias: Option<&str>) -> Scope {
        Scope {
            project: PathBuf::from("/project"),
            route: runtime.route(alias.map(str::to_owned)),
        }
    }

    fn binding(scope: Scope) -> Binding {
        Binding {
            scope,
            thread: "source-thread".into(),
            origin: "https://host.example".into(),
        }
    }

    fn routes() -> Vec<Route> {
        vec![
            Runtime::Codex.route(None),
            Runtime::Claude.route(None),
            Runtime::Codex.route(Some("openai/gpt-5".into())),
            Runtime::OpenCode.route(None),
            Runtime::OpenCode.route(Some("openai/gpt-5".into())),
        ]
    }

    #[test]
    fn the_start_uses_the_chosen_mode_and_confirms_yolo_only_when_applicable() {
        let source = scope(Runtime::Claude, None);
        let route = Runtime::Codex.route(Some("openai/gpt-5".into()));
        let inherited = start(
            &binding(source.clone()),
            &route,
            &routes(),
            "  review this  ",
            ModeRequest::Inherit,
            false,
        )
        .unwrap();
        assert_eq!(inherited.host, None);
        assert_eq!(inherited.source, "source-thread");
        assert_eq!(inherited.runtime, Runtime::Codex);
        assert_eq!(inherited.model.as_deref(), Some("openai/gpt-5"));
        assert_eq!(inherited.mode, ModeRequest::Inherit);
        assert_eq!(inherited.request, "review this");
        assert!(!inherited.yolo_confirmed);

        // Explicit YOLO confirms across all 4 runtimes.
        let all_routes = vec![
            Runtime::Codex.route(None),
            Runtime::Claude.route(None),
            Runtime::Antigravity.route(None),
            Runtime::OpenCode.route(Some("openai/gpt-5".into())),
        ];
        for target in &all_routes {
            let explicit_yolo = start(
                &binding(source.clone()),
                target,
                &all_routes,
                "ship it",
                ModeRequest::Level(Level::Yolo),
                false,
            )
            .unwrap();
            assert!(explicit_yolo.yolo_confirmed, "{target:?}");
            assert_eq!(explicit_yolo.mode, ModeRequest::Level(Level::Yolo));

            let inherited_yolo = start(
                &binding(source.clone()),
                target,
                &all_routes,
                "keep going",
                ModeRequest::Inherit,
                true,
            )
            .unwrap();
            assert!(inherited_yolo.yolo_confirmed, "{target:?}");
            assert_eq!(inherited_yolo.mode, ModeRequest::Inherit);

            let downgraded = start(
                &binding(source.clone()),
                target,
                &all_routes,
                "safer now",
                ModeRequest::Level(Level::Write),
                true,
            )
            .unwrap();
            assert!(!downgraded.yolo_confirmed, "{target:?}");
            assert_eq!(downgraded.mode, ModeRequest::Level(Level::Write));
        }
    }

    #[test]
    fn a_subscription_route_has_no_model_alias() {
        let source = scope(Runtime::Codex, None);
        let start = start(
            &binding(source),
            &Runtime::Claude.route(None),
            &routes(),
            "continue",
            ModeRequest::default(),
            false,
        )
        .unwrap();
        assert_eq!(start.runtime, Runtime::Claude);
        assert_eq!(start.model, None);
        assert_eq!(start.mode, ModeRequest::default());
        assert!(!start.yolo_confirmed);
    }

    #[test]
    fn a_route_the_host_no_longer_configures_is_refused() {
        let source = scope(Runtime::Codex, None);
        let stale = Runtime::Claude.route(Some("gone/model".into()));
        let error = start(
            &binding(source),
            &stale,
            &routes(),
            "continue",
            ModeRequest::default(),
            false,
        )
        .unwrap_err();
        assert!(error.contains("no longer configured"), "{error}");
    }

    #[test]
    fn an_empty_request_is_refused_before_it_reaches_the_host() {
        let source = scope(Runtime::Codex, None);
        let error = start(
            &binding(source),
            &Runtime::Codex.route(None),
            &routes(),
            "   ",
            ModeRequest::default(),
            false,
        )
        .unwrap_err();
        assert_eq!(error, "Write the request for the new session.");
    }

    #[test]
    fn opencode_is_a_target_on_an_api_model_only() {
        let source = scope(Runtime::Codex, None);
        let opencode = Runtime::OpenCode.route(None);
        let error = start(
            &binding(source.clone()),
            &opencode,
            &routes(),
            "continue",
            ModeRequest::default(),
            false,
        )
        .unwrap_err();
        assert!(error.contains("opencode:ALIAS"), "{error}");
        let api = Runtime::OpenCode.route(Some("openai/gpt-5".into()));
        let start = start(
            &binding(source),
            &api,
            &routes(),
            "continue",
            ModeRequest::default(),
            false,
        )
        .unwrap();
        assert_eq!(start.runtime, Runtime::OpenCode);
        assert_eq!(start.model.as_deref(), Some("openai/gpt-5"));
        assert!(supported_routes(&routes()).all(|route| route != &opencode));
    }

    #[test]
    fn the_default_route_is_the_exact_source_then_a_supported_route() {
        let source = scope(Runtime::Claude, None);
        assert_eq!(
            default_route(&source, &routes()),
            Some(Runtime::Claude.route(None))
        );
        let stale = scope(Runtime::Codex, Some("gone/model"));
        assert_eq!(
            default_route(&stale, &routes()),
            Some(Runtime::Codex.route(None)),
            "the same runtime first"
        );
        let unconfigured = scope(Runtime::Antigravity, None);
        assert_eq!(
            default_route(&unconfigured, &routes()),
            Some(Runtime::Codex.route(None)),
            "an OpenCode route without a model is skipped"
        );
        let hosted = scope(Runtime::OpenCode, Some("openai/gpt-5"));
        assert_eq!(
            default_route(&hosted, &routes()),
            Some(hosted.route.clone())
        );
        assert_eq!(default_route(&source, &[]), None);
    }

    #[test]
    fn a_form_only_matches_its_origin_scope_and_thread() {
        let source = scope(Runtime::Codex, None);
        let form = binding(source.clone());
        assert!(form.is_current(Some(&source), Some("source-thread"), "https://host.example"));
        assert!(!form.is_current(Some(&source), Some("other-thread"), "https://host.example"));
        assert!(!form.is_current(
            Some(&scope(Runtime::Claude, None)),
            Some("source-thread"),
            "https://host.example"
        ));
        assert!(!form.is_current(
            Some(&source),
            Some("source-thread"),
            "https://other.example"
        ));
        assert!(!form.is_current(None, Some("source-thread"), "https://host.example"));
    }

    #[test]
    fn a_handoff_matches_only_its_request_and_waits_past_the_ack() {
        let target = scope(Runtime::Claude, None);
        let result =
            serde_json::json!({"relation": "handoff", "session": "child", "scope": target});
        let frame = |id: &str| {
            LinkEvent::Host(Box::new(Server::WorkerReply {
                id: id.into(),
                error: None,
                result: Some(result.clone()),
            }))
        };
        assert_eq!(reply("this", &frame("other")), None);
        assert_eq!(
            reply(
                "this",
                &LinkEvent::Host(Box::new(Server::Ack { id: "this".into() }))
            ),
            None,
        );
        assert_eq!(
            reply("this", &frame("this")),
            Some(Reply::Started(target.route.label()))
        );
    }

    #[test]
    fn a_matching_error_and_a_disconnect_report_different_results() {
        let error = LinkEvent::Host(Box::new(Server::Error {
            id: Some("this".into()),
            message: "The source is running a turn.".into(),
        }));
        assert_eq!(reply("other", &error), None);
        assert_eq!(
            reply("this", &error),
            Some(Reply::Refused("The source is running a turn.".into())),
        );
        assert_eq!(
            reply(
                "this",
                &LinkEvent::Closed {
                    reason: "offline".into(),
                    stderr_tail: vec![]
                }
            ),
            Some(Reply::Unknown),
        );
    }
}
