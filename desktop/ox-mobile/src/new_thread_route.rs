//! Which harness and billing a new thread starts on, and how the phone names
//! one. The host may store a default for new threads
//! (`ProjectDirectory::new_thread_route`, capability `NEW_THREAD_ROUTE`); the
//! phone remembers the route it used last. Nothing here is drawn, so it is all
//! tested on the build machine.
use ox_desk_core::{
    host_protocol::ProjectEdit,
    runtime::{Billing, Route, Runtime},
};

/// Where the route a new thread starts on came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    /// The host's default for new threads.
    HostDefault,
    /// The route this phone used last, or the newest live session's.
    LastUsed,
}

/// What "New thread" does once the host has made the folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Start {
    /// Open the new conversation on this route straight away.
    Open(Route, Source),
    /// Show the route picker. `unavailable` is a host default the host no
    /// longer offers, shown so the person knows why they are asked.
    Ask { unavailable: Option<Route> },
}

/// Whether the host still offers `route`: a host default must be one of the
/// advertised routes exactly, so a removed alias or an uninstalled runtime is
/// caught.
pub(crate) fn offered(route: &Route, routes: &[Route]) -> bool {
    routes.contains(route)
}

/// The route "New thread" starts on.
///
/// The host default comes first when the host stores one (`supported`). If the
/// host no longer offers it, the phone asks rather than silently starting on
/// something else. Without a default, the remembered route is used while the
/// host still offers it (an API alias is let through, as before: the host's
/// catalog can list it late), else the phone asks.
pub(crate) fn choose(
    supported: bool,
    host_default: Option<&Route>,
    remembered: Option<Route>,
    routes: &[Route],
) -> Start {
    if supported && let Some(default) = host_default {
        return if offered(default, routes) {
            Start::Open(default.clone(), Source::HostDefault)
        } else {
            Start::Ask {
                unavailable: Some(default.clone()),
            }
        };
    }
    match remembered.filter(|route| routes.contains(route) || route.is_api()) {
        Some(route) => Start::Open(route, Source::LastUsed),
        None => Start::Ask { unavailable: None },
    }
}

/// The harness on its own, as the route control names it.
pub(crate) fn harness(runtime: Runtime) -> &'static str {
    runtime.name()
}

/// The provider or API side of a route: the subscription, or the OX API model.
pub(crate) fn billing(route: &Route) -> String {
    match (&route.billing, route.runtime) {
        (Billing::Subscription, Runtime::Antigravity) => "Google account".into(),
        (Billing::Subscription, _) => "subscription".into(),
        (Billing::Api(alias), _) => alias.clone(),
    }
}

/// "Codex · subscription", "Claude Code · fixture/demo": harness, then provider.
pub(crate) fn title(route: &Route) -> String {
    format!("{} · {}", harness(route.runtime), billing(route))
}

/// The host's default as Settings shows it, given what the host offers.
pub(crate) fn default_summary(
    supported: bool,
    default: Option<&Route>,
    routes: &[Route],
) -> Option<String> {
    if !supported {
        return None;
    }
    Some(match default {
        None => "No default. A new thread uses the route you used last, or asks.".into(),
        Some(route) if offered(route, routes) => title(route),
        Some(route) => format!(
            "{} · not available on this host now. New threads ask until you choose another.",
            title(route)
        ),
    })
}

/// The edit that sets, or with `None` clears, the host's default.
pub(crate) fn set_default(route: Option<Route>) -> ProjectEdit {
    ProjectEdit::NewThreadRoute { route }
}

/// The routes a picker lists: what the host offers, then a saved default it no
/// longer offers, so the person can see it and replace it.
pub(crate) fn picker_routes(routes: &[Route], default: Option<&Route>) -> Vec<(Route, bool)> {
    let mut rows: Vec<(Route, bool)> = routes.iter().map(|r| (r.clone(), true)).collect();
    if let Some(default) = default
        && !offered(default, routes)
    {
        rows.push((default.clone(), false));
    }
    rows
}

/// A draft moving to another route before its first message. One draft moves
/// between routes in the same folder; the phone does not keep one per route.
#[cfg(any(target_os = "ios", target_os = "android"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DraftMove {
    /// The conversation scope the draft leaves.
    pub from: ox_desk_core::host_protocol::Scope,
    /// The text the person was looking at when they switched.
    pub text: String,
}

/// What a route switch does with the draft text, once the destination opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DraftPlan {
    /// Empty the source route's copy, so switching back later cannot bring back
    /// text that has since moved on.
    pub clear_source: bool,
    /// Text that replaces whatever the destination route had cached.
    pub destination: Option<String>,
}

/// The text on screen moves with a route switch and wins over a draft the
/// destination route cached earlier. A blank draft moves nothing: the
/// destination keeps what it had and the source is left alone. Nothing here
/// sends; the plan only edits drafts.
pub(crate) fn draft_plan(moving: &str) -> DraftPlan {
    if moving.trim().is_empty() {
        DraftPlan {
            clear_source: false,
            destination: None,
        }
    } else {
        DraftPlan {
            clear_source: true,
            destination: Some(moving.to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::host_protocol::{
        Client, NEW_THREAD_ROUTE, PROJECTS, ProjectDirectory, SCRATCH,
    };

    fn codex() -> Route {
        Route::CODEX_SUBSCRIPTION
    }
    fn claude_api() -> Route {
        Runtime::Claude.route(Some("fixture/demo".into()))
    }

    /// The phone's per-route drafts for one folder, and what was sent, switched the
    /// way `Mobile` applies a `DraftPlan`: the source is cleared before it is put
    /// aside, the destination's cached draft is restored, then the plan applies.
    #[derive(Default)]
    struct Phone {
        drafts: std::collections::HashMap<&'static str, String>,
        on: &'static str,
        sent: Vec<String>,
    }

    impl Phone {
        fn shown(&self) -> &str {
            self.drafts.get(self.on).map_or("", String::as_str)
        }
        fn type_text(&mut self, text: &str) {
            self.drafts.insert(self.on, text.to_owned());
        }
        fn switch(&mut self, to: &'static str) {
            let plan = draft_plan(self.shown());
            if plan.clear_source {
                self.drafts.insert(self.on, String::new());
            }
            self.on = to;
            if let Some(text) = plan.destination {
                self.drafts.insert(to, text);
            }
        }
    }

    #[test]
    fn the_draft_on_screen_moves_with_every_route_switch() {
        let mut phone = Phone {
            on: "codex",
            ..Phone::default()
        };
        phone.type_text("fix the flaky test");
        phone.switch("claude");
        assert_eq!(phone.shown(), "fix the flaky test");
        assert_eq!(phone.drafts["codex"], "", "the source copy is cleared");
        phone.type_text("fix the flaky test on macOS");
        phone.switch("codex");
        assert_eq!(
            phone.shown(),
            "fix the flaky test on macOS",
            "the edited text wins over the older text cached for Codex"
        );
        assert_eq!(phone.drafts["claude"], "");
        assert!(phone.sent.is_empty(), "switching never sends");
    }

    #[test]
    fn a_blank_draft_leaves_the_destination_as_it_is() {
        let mut phone = Phone {
            on: "claude",
            ..Phone::default()
        };
        phone.type_text("kept for Claude");
        phone.on = "codex";
        phone.type_text("   ");
        phone.switch("claude");
        assert_eq!(phone.shown(), "kept for Claude");
        assert_eq!(phone.drafts["codex"], "   ", "a blank source is left alone");
        assert_eq!(
            draft_plan(""),
            DraftPlan {
                clear_source: false,
                destination: None
            }
        );
        assert!(phone.sent.is_empty());
    }

    #[test]
    fn the_host_default_wins_then_the_last_route_then_the_picker() {
        let routes = [codex(), claude_api()];
        assert_eq!(
            choose(true, Some(&claude_api()), Some(codex()), &routes),
            Start::Open(claude_api(), Source::HostDefault)
        );
        assert_eq!(
            choose(true, None, Some(codex()), &routes),
            Start::Open(codex(), Source::LastUsed)
        );
        assert_eq!(
            choose(true, None, None, &routes),
            Start::Ask { unavailable: None }
        );
        // A remembered subscription the host no longer offers is not used; an
        // API alias still is, as before the host default existed.
        let antigravity = Runtime::Antigravity.route(None);
        assert_eq!(
            choose(true, None, Some(antigravity), &routes),
            Start::Ask { unavailable: None }
        );
        let other = Route::codex_api("other".into());
        assert_eq!(
            choose(true, None, Some(other.clone()), &routes),
            Start::Open(other, Source::LastUsed)
        );
    }

    #[test]
    fn an_unavailable_default_asks_and_is_kept_in_the_picker() {
        let gone = Runtime::Claude.route(Some("removed".into()));
        let routes = [codex()];
        assert_eq!(
            choose(true, Some(&gone), Some(codex()), &routes),
            Start::Ask {
                unavailable: Some(gone.clone())
            },
            "a default that is gone is not replaced silently"
        );
        assert_eq!(
            picker_routes(&routes, Some(&gone)),
            vec![(codex(), true), (gone.clone(), false)]
        );
        assert_eq!(
            picker_routes(&routes, Some(&codex())),
            vec![(codex(), true)]
        );
        assert_eq!(
            default_summary(true, Some(&gone), &routes).unwrap(),
            "Claude Code · removed · not available on this host now. New threads ask until you choose another."
        );
    }

    #[test]
    fn an_older_host_without_the_capability_behaves_as_before() {
        let support = crate::defined_projects::support(&[PROJECTS.into(), SCRATCH.into()]);
        assert!(!support.new_thread_route);
        // Even a stray default is ignored without the capability.
        assert_eq!(
            choose(
                support.new_thread_route,
                Some(&claude_api()),
                Some(codex()),
                &[codex(), claude_api()]
            ),
            Start::Open(codex(), Source::LastUsed)
        );
        assert_eq!(default_summary(false, None, &[]), None, "Settings hides it");
        let support = crate::defined_projects::support(&[
            PROJECTS.into(),
            SCRATCH.into(),
            NEW_THREAD_ROUTE.into(),
        ]);
        assert!(support.new_thread_route);
        assert!(
            !crate::defined_projects::support(&[NEW_THREAD_ROUTE.into()]).new_thread_route,
            "edits travel as project edits, so projects are required"
        );
    }

    #[test]
    fn routes_are_named_harness_then_provider() {
        assert_eq!(title(&codex()), "Codex · subscription");
        assert_eq!(title(&claude_api()), "Claude Code · fixture/demo");
        assert_eq!(
            title(&Runtime::Antigravity.route(None)),
            "Antigravity · Google account"
        );
        assert_eq!(
            title(&Runtime::OpenCode.route(Some("sonnet".into()))),
            "OpenCode · sonnet"
        );
        assert_eq!(
            default_summary(true, None, &[]).unwrap(),
            "No default. A new thread uses the route you used last, or asks."
        );
        assert_eq!(
            default_summary(true, Some(&codex()), &[codex()]).unwrap(),
            "Codex · subscription"
        );
    }

    #[test]
    fn the_default_edit_is_the_host_protocol_frame() {
        let frame = |edit| {
            serde_json::to_value(Client::EditProject {
                id: "e".into(),
                edit,
                revision: Some(2),
            })
            .unwrap()
        };
        assert_eq!(
            frame(set_default(Some(claude_api()))),
            serde_json::json!({"type":"edit_project","id":"e","revision":2,"edit":{"type":"new_thread_route","route":{"runtime":"claude","billing":{"api":"fixture/demo"}}}})
        );
        assert_eq!(
            frame(set_default(None)),
            serde_json::json!({"type":"edit_project","id":"e","revision":2,"edit":{"type":"new_thread_route","route":null}})
        );
        // The listing carries it for the phone to read.
        let directory: ProjectDirectory = serde_json::from_value(serde_json::json!({
            "checkouts": [], "routes": [], "new_thread_route": {"runtime":"codex","billing":"subscription"}
        }))
        .unwrap();
        assert_eq!(directory.new_thread_route, Some(codex()));
    }
}
