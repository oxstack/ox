//! Resolve a pairing invitation's scoped target against one catalog snapshot.
//!
//! The invitation names an opaque `<thread>~<digest>` target. The digest binds
//! the thread to the project, runtime and billing route. This module only
//! accepts the target when exactly one live row, across every scope in the
//! snapshot, recomputes to the same digest.

use ox_desk_core::host_protocol::{Scope, ScopeState};
use ox_host_web::phone_link::{SessionTarget, session_target};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Resolved {
    pub scope: Scope,
    pub thread: String,
}

/// Return the one full scope and thread the target identifies.
///
/// Duplicate matching rows are ambiguous and treated as absent, even when
/// they share a scope.
pub(crate) fn resolve(scopes: &[ScopeState], target: &SessionTarget) -> Option<Resolved> {
    let mut found = None;
    for state in scopes {
        for row in &state.sessions {
            if session_target(&state.scope, &row.id).ok().as_deref() != Some(target.as_str()) {
                continue;
            }
            if found.is_some() {
                return None;
            }
            found = Some(Resolved {
                scope: state.scope.clone(),
                thread: row.id.clone(),
            });
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::{
        host_protocol::{ScopeState, SessionView},
        runtime::Route,
    };
    use serde_json::json;

    fn state(project: &str, routes: Route, ids: &[&str]) -> ScopeState {
        ScopeState {
            scope: Scope {
                project: project.into(),
                route: routes,
            },
            connection: "ready".into(),
            capabilities: Vec::new(),
            sessions: ids
                .iter()
                .map(|id| SessionView {
                    id: (*id).into(),
                    title: (*id).into(),
                    parent: None,
                    status: "idle".into(),
                    updated_at: 0,
                    capabilities: vec!["open".into()],
                    detail: json!({}),
                })
                .collect(),
            asks: Vec::new(),
            transcripts: Default::default(),
            detail: json!({"provider": "codex"}),
            synced: Default::default(),
        }
    }

    fn target(scope: &Scope, thread: &str) -> SessionTarget {
        SessionTarget::parse(&session_target(scope, thread).unwrap()).unwrap()
    }

    #[test]
    fn resolves_the_scope_and_thread_bound_by_the_digest() {
        let checkout = state(
            "/checkout",
            Route::CODEX_SUBSCRIPTION,
            &["thread-1", "thread-2"],
        );
        let payments = state("/payments", Route::CODEX_SUBSCRIPTION, &["thread-1"]);
        let expected = target(&checkout.scope, "thread-2");
        assert_eq!(
            resolve(&[payments, checkout], &expected),
            Some(Resolved {
                scope: Scope {
                    project: "/checkout".into(),
                    route: Route::CODEX_SUBSCRIPTION,
                },
                thread: "thread-2".into(),
            })
        );
    }

    #[test]
    fn the_same_thread_in_another_scope_does_not_match() {
        let checkout = state("/checkout", Route::CODEX_SUBSCRIPTION, &["thread-1"]);
        let payments = state("/payments", Route::CODEX_SUBSCRIPTION, &["thread-1"]);
        let expected = target(&checkout.scope, "thread-1");
        assert_eq!(resolve(&[payments], &expected), None);
    }

    #[test]
    fn a_changed_route_does_not_match() {
        let scope = Scope {
            project: "/checkout".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let expected = target(&scope, "thread-1");
        assert_eq!(
            resolve(
                &[state(
                    "/checkout",
                    Route::codex_api("example/model".into()),
                    &["thread-1"],
                )],
                &expected
            ),
            None
        );
    }

    #[test]
    fn duplicate_full_scope_and_id_rows_are_ambiguous() {
        let checkout = state("/checkout", Route::CODEX_SUBSCRIPTION, &["thread-1"]);
        let expected = target(&checkout.scope, "thread-1");
        assert_eq!(resolve(&[checkout.clone(), checkout], &expected), None);
    }

    #[test]
    fn a_target_that_is_not_in_the_snapshot_is_absent() {
        let scope = Scope {
            project: "/checkout".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let expected = target(&scope, "thread-2");
        assert_eq!(
            resolve(
                &[state("/checkout", Route::CODEX_SUBSCRIPTION, &["thread-1"])],
                &expected
            ),
            None
        );
    }
}
