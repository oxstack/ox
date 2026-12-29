//! The native "Continue in…" form's checks, kept apart from the GPUI screen so
//! they can be tested on the host.
//!
//! The form starts the same typed `Action::StartHandoff(HandoffStart)` the
//! desktop sheet and the web phone send. The destination is one of the host's
//! configured routes from the signed directory, never a route the phone invents,
//! and the operator can choose any supported permission mode including YOLO.

use ox_desk_core::{
    handoff::{HandoffStart, HandoffTransfer},
    host_protocol::{Scope, Server},
    links::LinkEvent,
    modes::{Level, ModeRequest},
    runtime::{Billing, Route, Runtime},
};
use std::path::PathBuf;

/// A paired remote host checkout that shares the source conversation's
/// repository and can receive a cross-host handoff.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RemoteDestination {
    pub pairing: String,
    pub origin: String,
    pub host_id: String,
    pub host_name: String,
    pub project: PathBuf,
    pub repository: String,
    pub routes: Vec<Route>,
}

/// Whether "Continue in…" targets the active host or another paired host.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum TargetHost {
    #[default]
    Current,
    Remote(RemoteDestination),
}

impl TargetHost {
    pub(crate) fn routes<'a>(&'a self, local_routes: &'a [Route]) -> &'a [Route] {
        match self {
            Self::Current => local_routes,
            Self::Remote(dest) => &dest.routes,
        }
    }

    pub(crate) fn remote(&self) -> Option<&RemoteDestination> {
        match self {
            Self::Current => None,
            Self::Remote(dest) => Some(dest),
        }
    }

    pub(crate) fn matches_destination(&self, dest: &RemoteDestination) -> bool {
        matches!(
            self,
            Self::Remote(current)
                if current.pairing == dest.pairing
                    && current.host_id == dest.host_id
                    && current.project == dest.project
                    && current.repository == dest.repository
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum InspectOutcome {
    Ready { window: Option<u64> },
    Recovered(String),
}

/// Generate a canonical lowercase hyphenated UUID v4 for a cross-host handoff
/// transfer. The host parses `InspectHandoffTarget`/`PrepareRemoteHandoff`'s
/// `id` as a UUID and preserves it in `HandoffTransfer.id`.
pub(crate) fn new_transfer_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Validate the receiving host's `InspectHandoffTarget` answer before sending
/// `PrepareRemoteHandoff` to the source host.
pub(crate) fn parse_inspect_reply(
    reply: &serde_json::Value,
    expected_host_id: &str,
    expected_repository: &str,
) -> Result<InspectOutcome, String> {
    if reply["host"].as_str() != Some(expected_host_id)
        || reply["repository"].as_str() != Some(expected_repository)
    {
        return Err("The selected host or checkout changed. Choose the destination again.".into());
    }
    if let Some(session) = reply["recovered"].as_str().filter(|s| !s.is_empty()) {
        return Ok(InspectOutcome::Recovered(session.to_owned()));
    }
    Ok(InspectOutcome::Ready {
        window: reply["window"].as_u64(),
    })
}

/// Validate that the prepared handoff packet matches the transfer id, target
/// host, target route, and repository before sending it to `ReceiveRemoteHandoff`.
pub(crate) fn validate_transfer_packet(
    packet: &HandoffTransfer,
    expected_id: &str,
    expected_host_id: &str,
    expected_route: &Route,
    expected_repository: &str,
) -> Result<(), String> {
    if packet.id != expected_id
        || packet.target_host != expected_host_id
        || packet.start.route() != *expected_route
        || packet.repository != expected_repository
    {
        return Err(
            "The source or destination checkout changed. Choose the destination again.".into(),
        );
    }
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ReceiveOutcome {
    AwaitingApproval,
    Started(String),
}

/// Interpret one `WorkerReply` payload from `ReceiveRemoteHandoff`.
pub(crate) fn parse_receive_reply(reply: &serde_json::Value) -> Result<ReceiveOutcome, String> {
    if reply["awaiting_approval"] == true {
        return Ok(ReceiveOutcome::AwaitingApproval);
    }
    let session = reply["session"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "The receiving host did not confirm a session.".to_owned())?;
    Ok(ReceiveOutcome::Started(session.to_owned()))
}

/// State machine for a cross-host handoff (`InspectHandoffTarget` →
/// `PrepareRemoteHandoff` → `ReceiveRemoteHandoff`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum RemotePhase {
    #[default]
    Idle,
    Inspecting,
    Preparing,
    Receiving,
    AwaitingApproval,
    Completed,
    Failed,
}

impl RemotePhase {
    pub(crate) fn in_flight(self) -> bool {
        matches!(
            self,
            Self::Inspecting | Self::Preparing | Self::Receiving | Self::AwaitingApproval
        )
    }

    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn status_label(self, host_name: &str) -> Option<String> {
        match self {
            Self::Inspecting => Some(format!("Checking checkout on {host_name}…")),
            Self::Preparing => Some("Preparing handoff on this host…".into()),
            Self::Receiving => Some(format!("Starting session on {host_name}…")),
            Self::AwaitingApproval => Some(format!("Waiting for approval on {host_name}…")),
            Self::Idle | Self::Completed | Self::Failed => None,
        }
    }

    pub(crate) fn begin(&mut self) {
        *self = Self::Inspecting;
    }

    pub(crate) fn on_inspected(&mut self, outcome: InspectOutcome) -> Option<String> {
        match outcome {
            InspectOutcome::Ready { .. } => {
                *self = Self::Preparing;
                None
            }
            InspectOutcome::Recovered(session) => {
                *self = Self::Completed;
                Some(session)
            }
        }
    }

    pub(crate) fn on_prepared(&mut self) {
        *self = Self::Receiving;
    }

    pub(crate) fn on_receive(&mut self, outcome: ReceiveOutcome) -> Option<String> {
        match outcome {
            ReceiveOutcome::AwaitingApproval => {
                *self = Self::AwaitingApproval;
                None
            }
            ReceiveOutcome::Started(session) => {
                *self = Self::Completed;
                Some(session)
            }
        }
    }

    pub(crate) fn on_failed(&mut self) {
        *self = Self::Failed;
    }
}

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
    Started { scope: Scope, session: String },
    Refused(String),
    Unknown,
}

/// Whether "Continue in…" returns to the form it had. A finished one stays while the
/// session it started has not been opened.
pub(crate) fn keeps_form(done: bool, unopened_session: bool) -> bool {
    !done || unopened_session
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
                    let session = result["session"].as_str().filter(|id| !id.is_empty())?;
                    if result["relation"] != "handoff" {
                        return None;
                    }
                    Some(Reply::Started {
                        scope: serde_json::from_value(result["scope"].clone()).ok()?,
                        session: session.to_owned(),
                    })
                });
                Some(target.unwrap_or(Reply::Unknown))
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

    #[test]
    fn a_finished_handoff_stays_until_its_session_is_opened() {
        assert!(keeps_form(false, false), "a request under way");
        assert!(
            keeps_form(true, true),
            "it started while the person was away"
        );
        assert!(!keeps_form(true, false), "opened, declined or unconfirmed");
    }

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
            serde_json::json!({"relation": "handoff", "session": "child", "scope": &target});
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
            Some(Reply::Started {
                scope: target,
                session: "child".into(),
            })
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

    #[test]
    fn target_host_switches_routes_between_local_and_remote_destination() {
        let local = routes();
        let remote_routes = vec![Runtime::Claude.route(None)];
        let dest = RemoteDestination {
            pairing: "pair-remote".into(),
            origin: "iroh://6666666666666666666666666666666666666666666666666666666666666666"
                .into(),
            host_id: "host-remote".into(),
            host_name: "Studio".into(),
            project: PathBuf::from("/remote/repo"),
            repository: "git@example.test:org/repo".into(),
            routes: remote_routes.clone(),
        };
        assert_eq!(TargetHost::Current.routes(&local), local.as_slice());
        assert!(TargetHost::Current.remote().is_none());
        let selected = TargetHost::Remote(dest.clone());
        assert_eq!(selected.remote(), Some(&dest));
        assert_eq!(selected.routes(&local), remote_routes.as_slice());
        assert!(selected.matches_destination(&dest));
        assert!(!TargetHost::Current.matches_destination(&dest));
    }

    #[test]
    fn new_transfer_id_produces_unique_canonical_uuids_preserved_by_host() {
        let first = new_transfer_id();
        let second = new_transfer_id();
        assert_ne!(first, second);
        for id in [&first, &second] {
            let parsed = uuid::Uuid::parse_str(id).expect("host requires a valid UUID");
            assert_eq!(parsed.get_version_num(), 4);
            assert_eq!(parsed.to_string(), *id);
        }
    }

    #[test]
    fn validate_transfer_packet_checks_id_host_route_and_repository() {
        let route = Runtime::Claude.route(None);
        let start = start(
            &binding(scope(Runtime::Codex, None)),
            &route,
            &routes(),
            "continue there",
            ModeRequest::Inherit,
            false,
        )
        .unwrap();
        let packet = ox_desk_core::handoff::HandoffTransfer {
            id: "tx-1".into(),
            target_host: "host-b".into(),
            repository: "git@example.test:org/repo".into(),
            start,
            source: ox_desk_core::handoff::HandoffSource {
                history_broker: None,
                host: None,
                scope: scope(Runtime::Codex, None),
                session: "source-thread".into(),
                native: None,
                title: "Source thread".into(),
                runtime: Runtime::Codex,
                route: Runtime::Codex.route(None),
                source_access: None,
                source_level: None,
                decision: ox_desk_core::modes::Decision::Inherited,
                selection: ox_desk_core::handoff::SelectionRefs::default(),
            },
            carried: Vec::new(),
            child_ceiling: None,
        };
        assert!(
            validate_transfer_packet(
                &packet,
                "tx-1",
                "host-b",
                &route,
                "git@example.test:org/repo"
            )
            .is_ok()
        );
        assert!(
            validate_transfer_packet(
                &packet,
                "tx-other",
                "host-b",
                &route,
                "git@example.test:org/repo"
            )
            .is_err()
        );
        assert!(
            validate_transfer_packet(
                &packet,
                "tx-1",
                "host-other",
                &route,
                "git@example.test:org/repo"
            )
            .is_err()
        );
        assert!(
            validate_transfer_packet(
                &packet,
                "tx-1",
                "host-b",
                &Runtime::Codex.route(None),
                "git@example.test:org/repo"
            )
            .is_err()
        );
        assert!(validate_transfer_packet(&packet, "tx-1", "host-b", &route, "org/other").is_err());
    }

    #[test]
    fn remote_handoff_inspect_prepare_and_receive_state_machine() {
        let mut phase = RemotePhase::default();
        assert!(!phase.in_flight());
        phase.begin();
        assert_eq!(phase, RemotePhase::Inspecting);
        assert!(phase.in_flight());

        // Host or repository mismatch is refused.
        assert!(
            parse_inspect_reply(
                &serde_json::json!({"host": "other", "repository": "org/repo"}),
                "host-b",
                "org/repo"
            )
            .is_err()
        );
        assert!(
            parse_inspect_reply(
                &serde_json::json!({"host": "host-b", "repository": "org/other"}),
                "host-b",
                "org/repo"
            )
            .is_err()
        );

        // Ready inspect transitions to Preparing.
        let ready = parse_inspect_reply(
            &serde_json::json!({"host": "host-b", "repository": "org/repo", "window": 128000}),
            "host-b",
            "org/repo",
        )
        .unwrap();
        assert_eq!(
            ready,
            InspectOutcome::Ready {
                window: Some(128000)
            }
        );
        assert_eq!(phase.on_inspected(ready), None);
        assert_eq!(phase, RemotePhase::Preparing);

        // Prepared transitions to Receiving.
        phase.on_prepared();
        assert_eq!(phase, RemotePhase::Receiving);

        // Awaiting approval holds in flight until final session confirmation arrives.
        let awaiting =
            parse_receive_reply(&serde_json::json!({"awaiting_approval": true})).unwrap();
        assert_eq!(awaiting, ReceiveOutcome::AwaitingApproval);
        assert_eq!(phase.on_receive(awaiting), None);
        assert_eq!(phase, RemotePhase::AwaitingApproval);
        assert!(phase.in_flight());

        let started =
            parse_receive_reply(&serde_json::json!({"session": "remote-thread-42"})).unwrap();
        assert_eq!(started, ReceiveOutcome::Started("remote-thread-42".into()));
        assert_eq!(
            phase.on_receive(started).as_deref(),
            Some("remote-thread-42")
        );
        assert_eq!(phase, RemotePhase::Completed);
        assert!(!phase.in_flight());

        // Missing/empty session id is rejected.
        assert!(parse_receive_reply(&serde_json::json!({})).is_err());
        assert!(parse_receive_reply(&serde_json::json!({"session": ""})).is_err());

        // Recovered session short-circuits directly to Completed.
        let mut recovered_phase = RemotePhase::default();
        recovered_phase.begin();
        let recovered = parse_inspect_reply(
            &serde_json::json!({
                "host": "host-b",
                "repository": "org/repo",
                "recovered": "existing-session"
            }),
            "host-b",
            "org/repo",
        )
        .unwrap();
        assert_eq!(
            recovered,
            InspectOutcome::Recovered("existing-session".into())
        );
        assert_eq!(
            recovered_phase.on_inspected(recovered).as_deref(),
            Some("existing-session")
        );
        assert_eq!(recovered_phase, RemotePhase::Completed);

        // Failure transitions cleanly.
        let mut failed = RemotePhase::default();
        failed.begin();
        failed.on_failed();
        assert_eq!(failed, RemotePhase::Failed);
        assert!(!failed.in_flight());
    }
}
