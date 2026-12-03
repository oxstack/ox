//! Decode live-catalog `Snapshot` and `Delta` frames into UI-agnostic mutations.
//!
//! Desktop and native mobile clients read the same host protocol. This module
//! owns the ordering and fallback rules for catalog frames so both consumers
//! observe identical semantics. It has no GPUI, socket or thread dependency:
//! the caller keeps the connection, its reader loop and its reconnection policy.
use crate::{
    asks::LockScreenDecisions,
    host_protocol::{AskView, Change, Cursor, NotificationKind, Scope, ScopeState, SessionView},
    runtime::RequestId,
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
    /// The one pending approval this alert raised, when the host proved its
    /// allow-once and deny pair. Absent when the thread has several pending asks.
    pub lock_screen: Option<LockScreenAsk>,
}

/// An approval a notification may answer in place: the host's request id, the
/// approval token the host issued for it, and the exact decision indices.
#[derive(Clone, Debug, PartialEq)]
pub struct LockScreenAsk {
    pub id: RequestId,
    pub token: String,
    pub decisions: LockScreenDecisions,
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
    // The host pushes an alert before the asks it raised, so the pair is looked up
    // in the whole delta, not in the changes already decoded.
    let asks = changes
        .iter()
        .find_map(|change| match change {
            Change::Asks { asks } => Some(asks.clone()),
            _ => None,
        })
        .unwrap_or_default();
    for change in changes {
        match change {
            Change::Notification {
                thread,
                title,
                event,
                goal_reached,
                detail,
            } => {
                let lock_screen = (event == NotificationKind::Approval)
                    .then(|| lock_screen_for(&thread, &asks))
                    .flatten();
                emit(LiveCatalogEvent::Notice(NotificationNotice {
                    cursor: cursor.clone(),
                    scope: scope.clone(),
                    thread,
                    title,
                    kind: event,
                    goal_reached,
                    detail,
                    lock_screen,
                }))?
            }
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

/// The approval an alert of `thread` may answer: the thread's only pending ask,
/// and only with a pair the host validated and a token it issued.
fn lock_screen_for(thread: &str, asks: &[AskView]) -> Option<LockScreenAsk> {
    let mut pending = asks
        .iter()
        .filter(|ask| ask.thread.as_deref() == Some(thread));
    let ask = pending.next()?;
    if pending.next().is_some() || ask.token.is_empty() {
        return None;
    }
    let decisions = ask
        .lock_screen?
        .validate(ask.choices.len(), ask.questions.len())?;
    Some(LockScreenAsk {
        id: ask.id.clone(),
        token: ask.token.clone(),
        decisions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        asks::{LockScreenDecisions, Question},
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
            lock_screen: None,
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
                lock_screen: None,
            })]
        );
    }

    fn paired_ask(thread: &str, id: i64, choices: &[&str]) -> AskView {
        AskView {
            id: RequestId::Number(id),
            token: format!("token-{id}"),
            choices: choices.iter().map(|c| (*c).to_owned()).collect(),
            lock_screen: Some(LockScreenDecisions {
                allow_once: 0,
                deny: 1,
            }),
            ..ask(Some(thread))
        }
    }

    fn approval_delta(asks: Vec<AskView>) -> Vec<Change> {
        vec![
            Change::Notification {
                thread: "t".into(),
                title: "Run".into(),
                event: NotificationKind::Approval,
                goal_reached: false,
                detail: "Run cargo test".into(),
            },
            Change::Asks { asks },
        ]
    }

    fn notice_lock_screen(events: Vec<LiveCatalogEvent>) -> Option<LockScreenAsk> {
        match events.into_iter().next() {
            Some(LiveCatalogEvent::Notice(notice)) => notice.lock_screen,
            other => panic!("expected a notice first, got {other:?}"),
        }
    }

    #[test]
    fn an_approval_alert_carries_the_pair_of_its_only_pending_ask() {
        let events = collect_delta(
            scope("/a"),
            cursor(1),
            approval_delta(vec![paired_ask("t", 7, &["Allow once", "Deny"])]),
        );
        assert_eq!(
            notice_lock_screen(events),
            Some(LockScreenAsk {
                id: RequestId::Number(7),
                token: "token-7".into(),
                decisions: LockScreenDecisions {
                    allow_once: 0,
                    deny: 1,
                },
            })
        );
    }

    #[test]
    fn an_approval_alert_attaches_nothing_when_its_thread_has_several_asks_or_no_pair() {
        let two = approval_delta(vec![
            paired_ask("t", 7, &["Allow once", "Deny"]),
            paired_ask("t", 8, &["Allow once", "Deny"]),
        ]);
        assert_eq!(
            notice_lock_screen(collect_delta(scope("/a"), cursor(1), two)),
            None
        );
        let unpaired = approval_delta(vec![AskView {
            lock_screen: None,
            ..paired_ask("t", 7, &["Allow once", "Deny"])
        }]);
        assert_eq!(
            notice_lock_screen(collect_delta(scope("/a"), cursor(1), unpaired)),
            None
        );
        // A pair the choices do not prove (a third choice) is not trusted either.
        let three = approval_delta(vec![paired_ask("t", 7, &["Allow once", "Deny", "Other"])]);
        assert_eq!(
            notice_lock_screen(collect_delta(scope("/a"), cursor(1), three)),
            None
        );
        let empty_token = approval_delta(vec![AskView {
            token: String::new(),
            ..paired_ask("t", 7, &["Allow once", "Deny"])
        }]);
        assert_eq!(
            notice_lock_screen(collect_delta(scope("/a"), cursor(1), empty_token)),
            None
        );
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
