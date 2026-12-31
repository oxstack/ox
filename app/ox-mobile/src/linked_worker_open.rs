//! Resolve a linked worker reported by the active parent and verify its session on the linked host.

use crate::move_open::{same_scope, scope_snapshot};
use ox_desk_core::{
    host_protocol::{Scope, ScopeState, Server, SessionView},
    links::LinkEvent,
    origin::{LinkedWorkerSummary, Origin, Relation},
    store::{Store, replica},
};
use ox_host_web::client::canonical_origin;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub(crate) struct Target {
    pub job: u64,
    pub host: Uuid,
    pub scope: Scope,
    pub thread: String,
}

impl Target {
    pub(crate) fn read(worker: &LinkedWorkerSummary) -> Option<Self> {
        let host = host_id(&worker.host)?;
        let target = worker.target.as_ref()?;
        if worker.job == 0
            || !target.scope.project.is_absolute()
            || !target.scope.route.runtime.supports_workers()
            || target.session.trim().is_empty()
            || target.session.len() > 256
            || target.session.chars().any(char::is_control)
        {
            return None;
        }
        Some(Self {
            job: worker.job,
            host,
            scope: target.scope.clone(),
            thread: target.session.clone(),
        })
    }

    pub(crate) fn still_listed(&self, roster: &[LinkedWorkerSummary]) -> bool {
        let mut candidates = roster.iter().filter(|worker| worker.job == self.job);
        candidates
            .next()
            .and_then(Self::read)
            .is_some_and(|target| {
                target.host == self.host
                    && target.thread == self.thread
                    && same_scope(&target.scope, &self.scope)
            })
            && candidates.next().is_none()
    }

    pub(crate) fn link_origin(&self, links: &Value) -> Option<String> {
        let links = links["hosts"].as_array()?;
        let mut candidates = links
            .iter()
            .filter(|link| link["id"].as_str().and_then(host_id) == Some(self.host));
        let candidate = candidates.next()?;
        let advertised = candidate["origin"].as_str()?;
        let origin = canonical_origin(advertised).filter(|origin| origin == advertised)?;
        if candidates.next().is_some()
            || links
                .iter()
                .filter(|link| {
                    link["origin"].as_str().and_then(canonical_origin).as_ref() == Some(&origin)
                })
                .count()
                != 1
        {
            return None;
        }
        Some(origin)
    }

    pub(crate) fn matches_host(&self, hello: Option<&str>) -> bool {
        hello.and_then(host_id) == Some(self.host)
    }

    pub(crate) fn has_worker(&self, parent: &Parent, snapshot: &ScopeState) -> bool {
        self.worker_row(parent, snapshot).is_some()
    }

    fn worker_row<'a>(&self, parent: &Parent, snapshot: &'a ScopeState) -> Option<&'a SessionView> {
        if snapshot.connection != "ready" || !same_scope(&self.scope, &snapshot.scope) {
            return None;
        }
        let archived = &snapshot.detail["archived"];
        if !archived.is_null()
            && archived.as_array().is_none_or(|ids| {
                ids.iter()
                    .any(|id| id.as_str().is_none_or(|id| id == self.thread))
            })
        {
            return None;
        }
        let mut rows = snapshot.sessions.iter().filter(|row| {
            row.id == self.thread || row.detail["row"]["id"].as_str() == Some(self.thread.as_str())
        });
        let row = rows.next()?;
        if rows.next().is_some()
            || row.id != self.thread
            || !row
                .capabilities
                .iter()
                .any(|capability| capability == "open")
            || replica::row(row).is_none_or(|parsed| parsed.id != self.thread || !parsed.worker)
        {
            return None;
        }
        let origin: Origin = serde_json::from_value(row.detail["origin"].clone()).ok()?;
        let linked = origin.linked.as_ref()?;
        (origin.relation == Relation::Worker
            && origin.job_id == self.job
            && origin.route == self.scope.route
            && row.detail.get("route").is_none_or(|route| {
                serde_json::from_value::<ox_desk_core::runtime::Route>(route.clone())
                    .is_ok_and(|route| route == self.scope.route)
            })
            && host_id(&linked.host) == Some(parent.host)
            && linked.parent.session.as_deref() == Some(parent.thread.as_str())
            && linked.parent.project.as_os_str() == parent.scope.project.as_os_str()
            && linked
                .parent
                .scope
                .as_ref()
                .is_some_and(|scope| same_scope(scope, &parent.scope)))
        .then_some(row)
    }

    /// Select through the real destination replica before discarding the source. Use only the
    /// catalog metadata here. After adoption the full snapshot is applied with the destination's
    /// own saved drafts already loaded, so the host can reconcile their restore markers once.
    pub(crate) fn select(&self, parent: &Parent, event: &LinkEvent, store: &mut Store) -> bool {
        if store.profile().project.as_os_str() != self.scope.project.as_os_str()
            || store.profile().route != self.scope.route
        {
            return false;
        }
        let LinkEvent::Host(frame) = event else {
            return false;
        };
        let Server::Snapshot { cursor, .. } = frame.as_ref() else {
            return false;
        };
        let Some(snapshot) = scope_snapshot(frame, &self.scope) else {
            return false;
        };
        let Some(mut row) = self.worker_row(parent, snapshot).cloned() else {
            return false;
        };
        if let Some(detail) = row.detail.as_object_mut() {
            detail.remove("restored_draft");
        }
        store.apply(LinkEvent::Host(Box::new(Server::Snapshot {
            cursor: cursor.clone(),
            scopes: vec![ScopeState {
                scope: snapshot.scope.clone(),
                connection: snapshot.connection.clone(),
                capabilities: Vec::new(),
                sessions: vec![row],
                asks: Vec::new(),
                transcripts: Default::default(),
                detail: json!({"provider": snapshot.detail["provider"]}),
                synced: Default::default(),
            }],
        })));
        store.select(&self.thread).is_ok()
    }
}

/// A host UUID is distinct from the phone's local pairing key. Only use
/// identities seen on the existing catalog connections, and only for labels.
#[derive(Default)]
pub(crate) struct HostIds(std::collections::HashMap<String, uuid::Uuid>);

impl HostIds {
    pub(crate) fn observe(&mut self, pairing: &str, id: Option<&str>) {
        if let Some(id) = id.and_then(host_id) {
            self.0.insert(pairing.to_owned(), id);
        } else {
            self.0.remove(pairing);
        }
    }

    pub(crate) fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.0.retain(|key, _| keep(key));
    }

    pub(crate) fn name<'a>(
        &self,
        host: &str,
        pairs: impl Iterator<Item = (&'a str, &'a str)>,
    ) -> Option<&'a str> {
        let id = host_id(host)?;
        let mut matches = pairs.filter(|(key, _)| self.0.get(*key) == Some(&id));
        let (_, name) = matches.next()?;
        (matches.next().is_none() && !name.trim().is_empty()).then_some(name)
    }

    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn pairing<'a>(
        &self,
        host: &str,
        keys: impl Iterator<Item = &'a str>,
    ) -> Option<&'a str> {
        let id = host_id(host)?;
        let mut matches = keys.filter(|key| self.0.get(*key) == Some(&id));
        let found = matches.next()?;
        matches.next().is_none().then_some(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::{
        actions::Action,
        host_protocol::Cursor,
        origin::{LinkedWorkerSession, WorkerMode},
        runtime::Route,
        store::Profile,
    };
    use std::sync::{Arc, Mutex};

    const SOURCE: &str = "0e3f6846-5d26-4e7f-800e-907f757fef16";
    const DESTINATION: &str = "edd36de1-6a9e-4a51-8d43-f1e307e5cb07";
    const ORIGIN: &str = "iroh://7777777777777777777777777777777777777777777777777777777777777777";

    fn parent() -> Parent {
        Parent {
            host: host_id(SOURCE).unwrap(),
            scope: Scope {
                project: "/source".into(),
                route: Route::CODEX_SUBSCRIPTION,
            },
            thread: "parent".into(),
        }
    }

    fn worker() -> LinkedWorkerSummary {
        LinkedWorkerSummary {
            job: 17,
            host: DESTINATION.into(),
            name: "Worker".into(),
            title: Some("Inspect results".into()),
            route: Route::CODEX_SUBSCRIPTION,
            status: "running".into(),
            ceiling: None,
            actual_model: None,
            target: Some(LinkedWorkerSession {
                scope: Scope {
                    project: "/linked-checkout".into(),
                    route: Route::CODEX_SUBSCRIPTION,
                },
                session: "linked-worker".into(),
            }),
            phone_target: Some("browser-only".into()),
        }
    }

    fn snapshot(parent: &Parent, target: &Target) -> ScopeState {
        ScopeState {
            scope: target.scope.clone(),
            connection: "ready".into(),
            capabilities: vec![],
            sessions: vec![SessionView {
                id: target.thread.clone(),
                title: "Inspect results".into(),
                parent: Some("destination-root".into()),
                status: "completed".into(),
                updated_at: 0,
                capabilities: vec!["open".into()],
                detail: json!({
                    "row": {
                        "id": target.thread,
                        "cwd": "/linked-checkout/worktree",
                        "modelProvider": "openai",
                        "parentThreadId": "destination-root"
                    },
                    "route": target.scope.route,
                    "worker": true,
                    "restored_draft": {"message": "send-1", "text": "Save the results"},
                    "origin": {
                        "linked": {
                            "host": SOURCE,
                            "device": "source-pairing",
                            "request_id": "fixture-request",
                            "parent": {
                                "project": parent.scope.project,
                                "scope": parent.scope,
                                "session": parent.thread,
                                "runtime": parent.scope.route.runtime
                            },
                            "verified_level": "read",
                            "link_ceiling": "read"
                        },
                        "relation": "worker",
                        "parent": {"project": target.scope.project},
                        "launch": "fixture-launch",
                        "by_operator": false,
                        "runtime": target.scope.route.runtime,
                        "route": target.scope.route,
                        "mode": WorkerMode::Session,
                        "job_id": target.job,
                        "requested": "read",
                        "ceiling": "read"
                    }
                }),
            }],
            asks: vec![],
            transcripts: Default::default(),
            detail: json!({"provider": "openai", "archived": []}),
            synced: Default::default(),
        }
    }

    fn frame(scopes: Vec<ScopeState>) -> LinkEvent {
        LinkEvent::Host(Box::new(Server::Snapshot {
            cursor: Cursor {
                epoch: "fixture".into(),
                seq: 1,
            },
            scopes,
        }))
    }

    #[test]
    fn a_name_requires_a_unique_current_pairing_for_the_reported_host() {
        let id = "ee93549c-9f90-4133-9593-826f33e56e14";
        let mut ids = HostIds::default();
        let pairs = [("a", "oscar-mini"), ("b", "air")];
        assert_eq!(ids.name(id, pairs.into_iter()), None);
        ids.observe("a", Some(id));
        assert_eq!(ids.name(id, pairs.into_iter()), Some("oscar-mini"));
        ids.observe("b", Some(id));
        assert_eq!(ids.name(id, pairs.into_iter()), None);
        ids.retain(|key| key != "b");
        assert_eq!(ids.name(id, pairs.into_iter()), Some("oscar-mini"));
        ids.observe("a", None);
        assert_eq!(ids.name(id, pairs.into_iter()), None);
    }

    #[test]
    fn only_one_signed_link_can_name_the_exact_saved_origin() {
        let target = Target::read(&worker()).unwrap();
        let link = json!({"id": DESTINATION, "origin": ORIGIN, "name": "Same label"});
        assert_eq!(
            target.link_origin(&json!({"hosts": [link]})).as_deref(),
            Some(ORIGIN)
        );
        assert!(target.matches_host(Some(DESTINATION)));
        assert!(!target.matches_host(Some(SOURCE)));
        assert!(!target.matches_host(None));
        for response in [
            json!({"hosts": [], "available": [link]}),
            json!({"hosts": [link, {"id": DESTINATION, "origin": "iroh://8888888888888888888888888888888888888888888888888888888888888888"}]}),
            json!({"hosts": [link, {"id": SOURCE, "origin": ORIGIN}]}),
            json!({"hosts": [{"id": DESTINATION, "origin": format!("{ORIGIN}/")}]}),
            json!({"hosts": [{"id": DESTINATION, "origin": "https://outside.example"}]}),
        ] {
            assert!(target.link_origin(&response).is_none());
        }
    }

    #[test]
    fn a_pending_open_tracks_the_same_roster_target_as_status_changes() {
        let original = worker();
        let target = Target::read(&original).unwrap();
        let mut current = original.clone();
        current.title = None;
        current.status = "completed".into();
        assert!(target.still_listed(&[current.clone()]));
        assert!(!target.still_listed(&[current.clone(), original]));
        current.target.as_mut().unwrap().scope.project = "/linked-checkout/.".into();
        assert!(!target.still_listed(&[current.clone()]));
        current.target = None;
        assert!(Target::read(&current).is_none());
        assert!(!target.still_listed(&[current]));
    }

    #[test]
    fn a_ready_worker_requires_its_one_open_row_and_retained_lineage() {
        let parent = parent();
        let target = Target::read(&worker()).unwrap();
        let valid = snapshot(&parent, &target);
        assert!(target.has_worker(&parent, &valid));
        for (field, value) in [
            ("/connection", json!("connecting")),
            ("/scope/project", json!("/linked-checkout/.")),
            (
                "/scope/route",
                json!(Route::codex_api("other/model".into())),
            ),
            ("/detail/archived", json!([target.thread])),
            ("/sessions/0/capabilities", json!([])),
            ("/sessions/0/detail/row", Value::Null),
            ("/sessions/0/detail/row/id", json!("wrong")),
            ("/sessions/0/detail/origin", Value::Null),
            ("/sessions/0/detail/origin/relation", json!("fork")),
            ("/sessions/0/detail/origin/job_id", json!(19)),
            ("/sessions/0/detail/origin/linked/host", json!(DESTINATION)),
            (
                "/sessions/0/detail/origin/linked/parent/session",
                json!("other"),
            ),
            (
                "/sessions/0/detail/origin/linked/parent/scope/project",
                json!("/source/."),
            ),
        ] {
            let mut invalid = serde_json::to_value(&valid).unwrap();
            *invalid.pointer_mut(field).unwrap() = value;
            assert!(
                !target.has_worker(&parent, &serde_json::from_value(invalid).unwrap()),
                "{field}"
            );
        }
        let mut duplicate = valid.clone();
        let mut shadow = valid.sessions[0].clone();
        shadow.id = "another-outer-id".into();
        duplicate.sessions.push(shadow);
        assert!(!target.has_worker(&parent, &duplicate));
    }

    #[test]
    fn selection_opens_the_child_worktree_and_keeps_draft_restore_for_adoption() {
        let parent = parent();
        let target = Target::read(&worker()).unwrap();
        let state = snapshot(&parent, &target);
        let actions = Arc::new(Mutex::new(Vec::new()));
        let sent = actions.clone();
        let mut store = Store::remote_client(
            Profile {
                project: target.scope.project.clone(),
                route: target.scope.route.clone(),
                provider: String::new(),
            },
            move |action, _| {
                sent.lock().unwrap().push(action);
                Ok("request".into())
            },
        );
        assert!(!target.select(
            &parent,
            &frame(vec![state.clone(), state.clone()]),
            &mut store
        ));
        assert!(actions.lock().unwrap().is_empty());
        let first = frame(vec![state]);
        assert!(target.select(&parent, &first, &mut store));
        assert_eq!(store.selected(), Some(target.thread.as_str()));
        assert_eq!(store.draft(Some(&target.thread)), "");
        store.edit(Some(&target.thread), "already restored text".into());
        store.seed_applied_restores([(target.thread.clone(), "send-1".into())]);
        store.apply(first);
        assert_eq!(store.selected(), Some(target.thread.as_str()));
        assert_eq!(store.draft(Some(&target.thread)), "already restored text");
        // Each snapshot replaces the transcripts, so each asks for the open thread's items.
        assert!(
            matches!(actions.lock().unwrap().as_slice(), [Action::SelectThread(thread), Action::ReadItems(first, None), Action::ReadItems(second, None)] if thread == &target.thread && first == thread && second == thread)
        );
    }

    #[test]
    fn a_provisional_connection_that_cannot_select_remains_unopened() {
        let parent = parent();
        let target = Target::read(&worker()).unwrap();
        let mut store = Store::remote_client(
            Profile {
                project: target.scope.project.clone(),
                route: target.scope.route.clone(),
                provider: String::new(),
            },
            |_, _| Err(std::io::Error::other("connection closed")),
        );
        assert!(!target.select(
            &parent,
            &frame(vec![snapshot(&parent, &target)]),
            &mut store
        ));
        assert!(store.selected().is_none());
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Parent {
    pub host: Uuid,
    pub scope: Scope,
    pub thread: String,
}

pub(crate) fn host_id(id: &str) -> Option<Uuid> {
    Uuid::parse_str(id).ok().filter(|id| !id.is_nil())
}
