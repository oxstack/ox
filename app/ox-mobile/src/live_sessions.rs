//! One host's live session list, as its `WatchCatalog` link reports it.
//!
//! The Activity screen's `Catalog` keeps the current host's list in this
//! model, and the All hosts overview keeps one per other paired host. Nothing
//! here draws or talks to a host, so it is tested on the build machine.
use crate::{
    defined_projects::{Recent, session_status},
    session_tree,
};
use ox_desk_core::{
    host_protocol::{Scope, ScopeState, SessionView},
    live_catalog::{LiveCatalogEvent, decode_snapshot},
};
use std::collections::{HashMap, HashSet};

/// Decode one snapshot frame and then say it is complete. The events are
/// the shared decoder's, unchanged and in its order; `complete` runs only
/// after every one of them was emitted, so a consumer can build a snapshot
/// aside and show it at that boundary instead of guessing from a quiet
/// channel.
pub(crate) fn decode_whole_snapshot<E>(
    scopes: Vec<ScopeState>,
    emit: impl FnMut(LiveCatalogEvent) -> Result<(), E>,
    complete: impl FnOnce() -> Result<(), E>,
) -> Result<(), E> {
    decode_snapshot(scopes, emit)?;
    complete()
}

#[derive(Default)]
pub(crate) struct LiveSessions {
    pub(crate) sessions: HashMap<Scope, HashMap<String, SessionView>>,
    pub(crate) archived: HashMap<Scope, HashSet<String>>,
    pub(crate) waiting: HashMap<Scope, HashSet<String>>,
    pub(crate) draft_waiting: HashSet<Scope>,
}

impl LiveSessions {
    /// Forget everything the host reported.
    pub(crate) fn clear(&mut self) {
        self.sessions.clear();
        self.archived.clear();
        self.waiting.clear();
        self.draft_waiting.clear();
    }

    /// Apply one event in the order the host sent it. Returns whether the
    /// event was a reset, after which any per-row view state is stale.
    pub(crate) fn apply(&mut self, event: LiveCatalogEvent) -> bool {
        match event {
            LiveCatalogEvent::Reset => {
                self.clear();
                return true;
            }
            LiveCatalogEvent::Archived(scope, ids) => {
                self.archived.insert(scope, ids);
            }
            LiveCatalogEvent::Waiting(scope, ids) => {
                self.waiting.insert(scope, ids);
            }
            LiveCatalogEvent::Replace(scope, rows) => {
                self.sessions.insert(
                    scope,
                    rows.into_iter().map(|row| (row.id.clone(), row)).collect(),
                );
            }
            LiveCatalogEvent::Update(scope, row) => {
                self.sessions
                    .entry(scope)
                    .or_default()
                    .insert(row.id.clone(), row);
            }
            LiveCatalogEvent::DraftWaiting(scope, true) => {
                self.draft_waiting.insert(scope);
            }
            LiveCatalogEvent::DraftWaiting(scope, false) => {
                self.draft_waiting.remove(&scope);
            }
            LiveCatalogEvent::Notice(_) => {}
        }
        false
    }

    pub(crate) fn archived_id(&self, scope: &Scope, id: &str) -> bool {
        self.archived
            .get(scope)
            .is_some_and(|archived| archived.contains(id))
    }

    pub(crate) fn title_for(&self, scope: &Scope, id: &str) -> Option<String> {
        let row = self.sessions.get(scope)?.get(id)?;
        (!self.archived_id(scope, id) && !row.title.trim().is_empty()).then(|| row.title.clone())
    }

    /// Project-list rows use the same role and parent caption for live and
    /// historical sessions.
    pub(crate) fn recent_session(&self, scope: &Scope, row: &SessionView, live: bool) -> Recent {
        let waiting = live
            && self
                .waiting
                .get(scope)
                .is_some_and(|ids| ids.contains(&row.id));
        let (role, origin) = session_tree::classify_session(row);
        let native_parent = session_tree::session_parent_id(row);
        let parent = session_tree::parent_lookup(scope, origin.as_ref(), native_parent);
        let handoff = origin.as_ref().is_some_and(|stamp| {
            stamp.relation == ox_desk_core::origin::Relation::Handoff || stamp.handoff.is_some()
        });
        let parent_hint = role
            .is_subordinate()
            .then(|| {
                if let Some(origin) = origin.as_ref() {
                    if let Some(linked) = origin.linked.as_ref() {
                        return if linked.host.trim().is_empty() {
                            Some("Lead on another host".into())
                        } else {
                            Some(format!("Lead on {}", linked.host))
                        };
                    }
                    if let Some(parent_id) = origin.parent.session.as_deref()
                        && let Some(parent_scope) = origin.parent.scope.as_ref()
                        && let Some(title) = self.title_for(parent_scope, parent_id)
                    {
                        return Some(format!("Under {title}"));
                    }
                    let leaf = origin
                        .parent
                        .project
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| origin.parent.project.display().to_string());
                    return Some(format!("Lead in {leaf}"));
                }
                native_parent
                    .and_then(|parent_id| self.title_for(scope, parent_id))
                    .map(|title| format!("Under {title}"))
            })
            .flatten();
        Recent {
            scope: scope.clone(),
            id: row.id.clone(),
            title: if row.title.is_empty() {
                row.id.clone()
            } else {
                row.title.clone()
            },
            updated_at: row.updated_at,
            status: session_status(&row.status, waiting),
            live,
            role,
            parent,
            handoff,
            parent_hint,
        }
    }

    /// Every listed session that is not archived.
    pub(crate) fn recent(&self) -> Vec<Recent> {
        let mut out = Vec::new();
        for (scope, sessions) in &self.sessions {
            for row in sessions.values() {
                if !self.archived_id(scope, &row.id) {
                    out.push(self.recent_session(scope, row, true));
                }
            }
        }
        out
    }

    /// How many listed conversations, and drafts without a row, need the user.
    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn waiting_count(&self) -> usize {
        let listed = |scope: &Scope, id: &String| {
            !self.archived_id(scope, id)
                && self
                    .sessions
                    .get(scope)
                    .is_some_and(|sessions| sessions.contains_key(id))
        };
        self.draft_waiting.len()
            + self
                .waiting
                .iter()
                .map(|(scope, ids)| ids.iter().filter(|id| listed(scope, id)).count())
                .sum::<usize>()
    }

    /// The listed rows that are not archived, as a saved copy keeps them.
    pub(crate) fn rows(&self) -> Vec<(Scope, SessionView)> {
        self.sessions
            .iter()
            .flat_map(|(scope, rows)| {
                rows.values()
                    .filter(|row| !self.archived_id(scope, &row.id))
                    .map(|row| (scope.clone(), row.clone()))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::defined_projects::Status;
    use ox_desk_core::runtime::Route;

    fn scope(project: &str) -> Scope {
        Scope {
            project: project.into(),
            route: Route::CODEX_SUBSCRIPTION,
        }
    }

    fn row(id: &str, status: &str) -> SessionView {
        SessionView {
            id: id.into(),
            title: format!("Title {id}"),
            parent: None,
            status: status.into(),
            updated_at: 10,
            capabilities: Vec::new(),
            detail: serde_json::Value::Null,
        }
    }

    #[test]
    fn events_build_the_list_the_host_reported() {
        let mut live = LiveSessions::default();
        let work = scope("/work");
        assert!(live.apply(LiveCatalogEvent::Reset));
        assert!(!live.apply(LiveCatalogEvent::Replace(
            work.clone(),
            vec![row("a", "idle"), row("b", "running")]
        )));
        live.apply(LiveCatalogEvent::Waiting(
            work.clone(),
            HashSet::from(["a".to_owned()]),
        ));
        live.apply(LiveCatalogEvent::Update(work.clone(), row("c", "idle")));
        live.apply(LiveCatalogEvent::Archived(
            work.clone(),
            HashSet::from(["c".to_owned()]),
        ));
        let mut recent = live.recent();
        recent.sort_by(|a, b| a.id.cmp(&b.id));
        let states: Vec<_> = recent.iter().map(|r| (r.id.as_str(), r.status)).collect();
        assert_eq!(
            states,
            vec![("a", Status::NeedsApproval), ("b", Status::Live)]
        );
        assert!(recent.iter().all(|r| r.live));
        assert_eq!(live.rows().len(), 2);
        assert_eq!(live.title_for(&work, "a").as_deref(), Some("Title a"));
        assert_eq!(live.title_for(&work, "c"), None);
        live.apply(LiveCatalogEvent::DraftWaiting(work.clone(), true));
        assert!(live.draft_waiting.contains(&work));
        live.apply(LiveCatalogEvent::DraftWaiting(work.clone(), false));
        assert!(live.draft_waiting.is_empty());
        assert!(live.apply(LiveCatalogEvent::Reset));
        assert!(live.recent().is_empty());
    }

    #[test]
    fn a_snapshot_is_complete_only_after_its_last_event() {
        let state = |project: &str| ScopeState {
            scope: scope(project),
            connection: String::new(),
            capabilities: Vec::new(),
            sessions: vec![row("a", "idle")],
            asks: Vec::new(),
            transcripts: Default::default(),
            detail: serde_json::Value::Null,
            synced: Default::default(),
        };
        let seen = std::cell::RefCell::new(Vec::new());
        decode_whole_snapshot(
            vec![state("/a"), state("/b")],
            |event| {
                seen.borrow_mut()
                    .push(format!("{event:?}").split('(').next().unwrap().to_owned());
                Ok::<_, ()>(())
            },
            || {
                seen.borrow_mut().push("Complete".into());
                Ok(())
            },
        )
        .unwrap();
        let seen = seen.into_inner();
        assert_eq!(seen.first().map(String::as_str), Some("Reset"));
        assert_eq!(seen.last().map(String::as_str), Some("Complete"));
        assert_eq!(seen.iter().filter(|e| *e == "Complete").count(), 1);
        assert_eq!(seen.iter().filter(|e| *e == "Replace").count(), 2);

        // A consumer that stopped part way never hears the snapshot is whole.
        let mut sent = 0;
        let mut completed = false;
        let result = decode_whole_snapshot(
            vec![state("/a"), state("/b")],
            |_| {
                sent += 1;
                if sent == 3 { Err(()) } else { Ok(()) }
            },
            || {
                completed = true;
                Ok(())
            },
        );
        assert!(result.is_err());
        assert!(!completed);
    }

    #[test]
    fn a_saved_row_is_never_waiting() {
        let mut live = LiveSessions::default();
        let work = scope("/work");
        live.apply(LiveCatalogEvent::Waiting(
            work.clone(),
            HashSet::from(["a".to_owned()]),
        ));
        let saved = live.recent_session(&work, &row("a", "idle"), false);
        assert_eq!(saved.status, Status::Idle);
        assert!(!saved.live);
    }
}
