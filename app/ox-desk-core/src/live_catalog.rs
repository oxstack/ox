//! Decode live-catalog `Snapshot` and `Delta` frames into UI-agnostic mutations.
//!
//! Desktop and native mobile clients read the same host protocol. This module
//! owns the ordering and fallback rules for catalog frames so both consumers
//! observe identical semantics. It has no GPUI, socket or thread dependency:
//! the caller keeps the connection, its reader loop and its reconnection policy.
use crate::host_protocol::{
    ApprovalRef, AskView, Change, Cursor, NotificationKind, Scope, ScopeState, SessionView,
};
use serde_json::Value;
use std::collections::HashSet;

/// One catalog mutation decoded from a host frame.
///
/// A desktop client adds its local presentation (the host name on a notice, a
/// cached row); a native client can apply the same variants directly.
#[derive(Clone, Debug, PartialEq)]
pub enum LiveCatalogEvent {
    /// Every earlier view of the catalog is stale; start from empty.
    Reset,
    Archived(Scope, HashSet<String>),
    DraftWaiting(Scope, bool),
    Waiting(Scope, HashSet<String>),
    Replace(Scope, Vec<SessionView>),
    Update(Scope, SessionView),
    /// A notification with the cursor and scope it arrived under. The host
    /// name is a client-local decoration, so the caller supplies it.
    Notice(NotificationNotice),
}

#[derive(Clone, Debug, PartialEq)]
pub struct NotificationNotice {
    pub cursor: Cursor,
    pub scope: Scope,
    pub thread: String,
    pub title: String,
    pub kind: NotificationKind,
    pub goal_reached: bool,
    /// What the alert is about, as the host wrote it; empty when it said nothing.
    pub detail: String,
    /// The approval this alert is about, as the host sent it with the change.
    pub approval: Option<ApprovalRef>,
}

/// Decode a `Server::Snapshot` and emit its events in protocol order.
///
/// Emits `Reset`, then for each scope: `Archived` when the scope carries an
/// archived list, `DraftWaiting`, `Waiting` and `Replace`. `decode` stops at
/// the first error returned by `emit`, so a closed channel ends the read
/// loop exactly as the direct send did.
pub fn decode_snapshot<E>(
    scopes: Vec<ScopeState>,
    mut emit: impl FnMut(LiveCatalogEvent) -> Result<(), E>,
) -> Result<(), E> {
    emit(LiveCatalogEvent::Reset)?;
    for state in scopes {
        let ScopeState {
            scope,
            sessions,
            asks,
            detail,
            ..
        } = state;
        if let Ok(ids) = serde_json::from_value(detail["archived"].clone()) {
            emit(LiveCatalogEvent::Archived(scope.clone(), ids))?;
        }
        // An empty (or absent) `draft_requests` list defers to the asks: an ask
        // without a thread is a draft the user has not sent yet.
        let draft = detail["draft_requests"]
            .as_array()
            .is_some_and(|ids| !ids.is_empty())
            || asks.iter().any(|ask| ask.thread.is_none());
        emit(LiveCatalogEvent::DraftWaiting(scope.clone(), draft))?;
        let waiting = waiting_threads(&detail, asks);
        emit(LiveCatalogEvent::Waiting(scope.clone(), waiting))?;
        emit(LiveCatalogEvent::Replace(scope, sessions))?;
    }
    Ok(())
}

/// How many sessions a catalog shows running and how many wait for an approval,
/// as a host's fleet card counts them. Archived sessions are left out; a draft
/// waiting for its first approval counts once for its scope.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ActivityCounts {
    pub approvals: usize,
    pub running: usize,
}

/// Count a catalog snapshot's scopes for [`ActivityCounts`]. The host answers
/// `Client::FleetSummary` with this; a client reading an older host counts its
/// `WatchCatalog` snapshot the same way.
pub fn activity_counts(scopes: Vec<ScopeState>) -> ActivityCounts {
    let mut counts = ActivityCounts::default();
    let mut archived = HashSet::new();
    let mut waiting = HashSet::new();
    let Ok(()) = decode_snapshot(scopes, |event| {
        match event {
            LiveCatalogEvent::Archived(_, ids) => archived = ids,
            LiveCatalogEvent::Waiting(_, ids) => waiting = ids,
            LiveCatalogEvent::DraftWaiting(_, pending) => counts.approvals += usize::from(pending),
            LiveCatalogEvent::Replace(_, sessions) => {
                for session in sessions {
                    if !archived.contains(&session.id) {
                        if waiting.contains(&session.id) {
                            counts.approvals += 1;
                        }
                        if session.status == "running" {
                            counts.running += 1;
                        }
                    }
                }
                archived.clear();
                waiting.clear();
            }
            _ => {}
        }
        Ok::<_, std::convert::Infallible>(())
    });
    counts
}

/// Decode a `Server::Delta` and emit its events in change order.
///
/// A `State` change emits only the keys it carries; a missing key leaves that
/// part of the view unchanged.
pub fn decode_delta<E>(
    scope: Scope,
    cursor: Cursor,
    changes: Vec<Change>,
    mut emit: impl FnMut(LiveCatalogEvent) -> Result<(), E>,
) -> Result<(), E> {
    for change in changes {
        match change {
            Change::Notification {
                thread,
                title,
                event,
                goal_reached,
                detail,
                approval,
            } => emit(LiveCatalogEvent::Notice(NotificationNotice {
                cursor: cursor.clone(),
                scope: scope.clone(),
                thread,
                title,
                kind: event,
                goal_reached,
                detail,
                approval,
            }))?,
            Change::Sessions { sessions } => {
                emit(LiveCatalogEvent::Replace(scope.clone(), sessions))?
            }
            Change::Session { session } => emit(LiveCatalogEvent::Update(scope.clone(), session))?,
            Change::Asks { asks } => {
                emit(LiveCatalogEvent::DraftWaiting(
                    scope.clone(),
                    asks.iter().any(|ask| ask.thread.is_none()),
                ))?;
                emit(LiveCatalogEvent::Waiting(
                    scope.clone(),
                    waiting_threads_from_asks(asks),
                ))?;
            }
            Change::State { detail, .. } => {
                if let Some(ids) = detail["draft_requests"].as_array() {
                    emit(LiveCatalogEvent::DraftWaiting(
                        scope.clone(),
                        !ids.is_empty(),
                    ))?;
                }
                if let Ok(ids) = serde_json::from_value(detail["request_threads"].clone()) {
                    emit(LiveCatalogEvent::Waiting(scope.clone(), ids))?;
                }
                if let Ok(ids) = serde_json::from_value(detail["archived"].clone()) {
                    emit(LiveCatalogEvent::Archived(scope.clone(), ids))?;
                }
            }
            _ => (),
        }
    }
    Ok(())
}

/// `request_threads` is authoritative when the host sent it; an older host
/// that omits it still reports the threads through the ask list.
fn waiting_threads(detail: &Value, asks: Vec<AskView>) -> HashSet<String> {
    serde_json::from_value(detail["request_threads"].clone())
        .unwrap_or_else(|_| waiting_threads_from_asks(asks))
}

fn waiting_threads_from_asks(asks: Vec<AskView>) -> HashSet<String> {
    asks.into_iter().filter_map(|ask| ask.thread).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        asks::Question,
        host_protocol::{ScopeState, SessionView},
        runtime::{RequestId, Route},
    };
    use serde_json::json;
    use std::collections::BTreeMap;

    fn scope(project: &str) -> Scope {
        Scope {
            project: project.into(),
            route: Route::CODEX_SUBSCRIPTION,
        }
    }

    fn cursor(seq: u64) -> Cursor {
        Cursor {
            epoch: "epoch".into(),
            seq,
        }
    }

    fn session(id: &str) -> SessionView {
        SessionView {
            id: id.into(),
            title: id.into(),
            parent: None,
            status: "running".into(),
            updated_at: 0,
            capabilities: Vec::new(),
            detail: json!({}),
        }
    }

    fn ask(thread: Option<&str>) -> AskView {
        AskView {
            changes: Vec::new(),
            command: None,
            id: RequestId::Number(1),
            token: "token".into(),
            thread: thread.map(str::to_owned),
            turn: None,
            item: None,
            choice_details: Vec::new(),
            title: "ask".into(),
            detail: String::new(),
            choices: Vec::new(),
            questions: Vec::<Question>::new(),
            held_for_parent: false,
            lock_screen: None,
            secret: None,
        }
    }

    fn state(scope: Scope, detail: Value) -> ScopeState {
        ScopeState {
            scope,
            connection: "connection".into(),
            capabilities: Vec::new(),
            sessions: vec![session("s")],
            asks: Vec::new(),
            transcripts: BTreeMap::new(),
            detail,
            synced: Default::default(),
        }
    }

    fn collect_snapshot(scopes: Vec<ScopeState>) -> Vec<LiveCatalogEvent> {
        let mut events = Vec::new();
        decode_snapshot(scopes, |event| {
            events.push(event);
            Ok::<(), ()>(())
        })
        .unwrap();
        events
    }

    fn collect_delta(scope: Scope, cursor: Cursor, changes: Vec<Change>) -> Vec<LiveCatalogEvent> {
        let mut events = Vec::new();
        decode_delta(scope, cursor, changes, |event| {
            events.push(event);
            Ok::<(), ()>(())
        })
        .unwrap();
        events
    }

    #[test]
    fn snapshot_emits_reset_then_each_scope_in_order() {
        let a = scope("/a");
        let events = collect_snapshot(vec![state(
            a.clone(),
            json!({
                "archived": ["old"],
                "draft_requests": ["draft"],
                "request_threads": ["thread"],
            }),
        )]);
        assert_eq!(
            events,
            vec![
                LiveCatalogEvent::Reset,
                LiveCatalogEvent::Archived(a.clone(), HashSet::from(["old".to_owned()])),
                LiveCatalogEvent::DraftWaiting(a.clone(), true),
                LiveCatalogEvent::Waiting(a.clone(), HashSet::from(["thread".to_owned()])),
                LiveCatalogEvent::Replace(a, vec![session("s")]),
            ]
        );
    }

    #[test]
    fn snapshot_defers_missing_keys_to_the_asks() {
        let a = scope("/a");
        let mut scope_state = state(a.clone(), json!({}));
        scope_state.asks = vec![ask(None), ask(Some("thread"))];
        let events = collect_snapshot(vec![scope_state]);
        assert_eq!(
            events,
            vec![
                LiveCatalogEvent::Reset,
                LiveCatalogEvent::DraftWaiting(a.clone(), true),
                LiveCatalogEvent::Waiting(a.clone(), HashSet::from(["thread".to_owned()])),
                LiveCatalogEvent::Replace(a, vec![session("s")]),
            ]
        );
    }

    #[test]
    fn snapshot_prefers_request_threads_over_the_asks() {
        let a = scope("/a");
        let mut scope_state = state(a.clone(), json!({ "request_threads": ["host"] }));
        scope_state.asks = vec![ask(Some("ask"))];
        let events = collect_snapshot(vec![scope_state]);
        assert_eq!(
            events,
            vec![
                LiveCatalogEvent::Reset,
                LiveCatalogEvent::DraftWaiting(a.clone(), false),
                LiveCatalogEvent::Waiting(a.clone(), HashSet::from(["host".to_owned()])),
                LiveCatalogEvent::Replace(a, vec![session("s")]),
            ]
        );
    }

    #[test]
    fn snapshot_skips_archived_when_the_scope_has_no_ids() {
        let a = scope("/a");
        let events = collect_snapshot(vec![state(a.clone(), json!({}))]);
        assert_eq!(
            events,
            vec![
                LiveCatalogEvent::Reset,
                LiveCatalogEvent::DraftWaiting(a.clone(), false),
                LiveCatalogEvent::Waiting(a.clone(), HashSet::new()),
                LiveCatalogEvent::Replace(a, vec![session("s")]),
            ]
        );
    }

    #[test]
    fn delta_emits_session_updates_and_replacements() {
        let a = scope("/a");
        let events = collect_delta(
            a.clone(),
            cursor(3),
            vec![
                Change::Session {
                    session: session("one"),
                },
                Change::Sessions {
                    sessions: vec![session("two")],
                },
            ],
        );
        assert_eq!(
            events,
            vec![
                LiveCatalogEvent::Update(a.clone(), session("one")),
                LiveCatalogEvent::Replace(a, vec![session("two")]),
            ]
        );
    }

    #[test]
    fn delta_asks_emit_draft_then_waiting() {
        let a = scope("/a");
        let events = collect_delta(
            a.clone(),
            cursor(1),
            vec![Change::Asks {
                asks: vec![ask(None), ask(Some("thread"))],
            }],
        );
        assert_eq!(
            events,
            vec![
                LiveCatalogEvent::DraftWaiting(a.clone(), true),
                LiveCatalogEvent::Waiting(a.clone(), HashSet::from(["thread".to_owned()])),
            ]
        );
    }

    #[test]
    fn delta_state_missing_keys_stay_unchanged() {
        let events = collect_delta(
            scope("/a"),
            cursor(1),
            vec![Change::State {
                connection: "connection".into(),
                capabilities: Vec::new(),
                detail: json!({}),
            }],
        );
        assert!(events.is_empty());
    }

    #[test]
    fn delta_state_emits_present_keys_in_order() {
        let a = scope("/a");
        let events = collect_delta(
            a.clone(),
            cursor(1),
            vec![Change::State {
                connection: "connection".into(),
                capabilities: Vec::new(),
                detail: json!({
                    "draft_requests": [],
                    "request_threads": ["thread"],
                    "archived": ["old"],
                }),
            }],
        );
        assert_eq!(
            events,
            vec![
                LiveCatalogEvent::DraftWaiting(a.clone(), false),
                LiveCatalogEvent::Waiting(a.clone(), HashSet::from(["thread".to_owned()])),
                LiveCatalogEvent::Archived(a, HashSet::from(["old".to_owned()])),
            ]
        );
    }

    #[test]
    fn delta_notification_keeps_cursor_scope_and_metadata() {
        let a = scope("/a");
        let events = collect_delta(
            a.clone(),
            cursor(9),
            vec![Change::Notification {
                thread: "thread".into(),
                title: "Done".into(),
                event: NotificationKind::Finished,
                goal_reached: true,
                detail: "All green".into(),
                approval: None,
            }],
        );
        assert_eq!(
            events,
            vec![LiveCatalogEvent::Notice(NotificationNotice {
                cursor: cursor(9),
                scope: a,
                thread: "thread".into(),
                title: "Done".into(),
                kind: NotificationKind::Finished,
                goal_reached: true,
                detail: "All green".into(),
                approval: None,
            })]
        );
    }

    #[test]
    fn delta_notification_passes_its_approval_reference_through_unchanged() {
        use crate::{asks::LockScreenDecisions, runtime::RequestId};
        let approval = ApprovalRef {
            id: RequestId::Number(7),
            decisions: LockScreenDecisions {
                allow_once: 0,
                deny: 1,
            },
            reference: "r".repeat(43),
        };
        let events = collect_delta(
            scope("/a"),
            cursor(1),
            vec![Change::Notification {
                thread: "t".into(),
                title: "Run".into(),
                event: NotificationKind::Approval,
                goal_reached: false,
                detail: "Run cargo test".into(),
                approval: Some(approval.clone()),
            }],
        );
        let [LiveCatalogEvent::Notice(notice)] = events.as_slice() else {
            panic!("expected one notice, got {events:?}");
        };
        assert_eq!(notice.approval, Some(approval));
    }

    #[test]
    fn an_emit_error_stops_decoding_at_once() {
        let mut emitted = 0;
        let result: Result<(), &'static str> = decode_snapshot(
            vec![state(scope("/a"), json!({ "archived": ["old"] }))],
            |_| {
                emitted += 1;
                Err("closed")
            },
        );
        assert_eq!(result, Err("closed"));
        assert_eq!(emitted, 1, "only Reset is delivered before the error");
    }
}
