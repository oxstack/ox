//! A legacy client's catalog and approval list are whole-scope replacements.
//! Keep each sender's rows before projecting one list onto the public socket.
use super::{Backend, Pool, ownership::Slot};
use ox_desk_core::{
    host_protocol::{
        AskView, Change, Cursor, FleetSummary, ProcessView, Scope, ScopeState, Server, SessionView,
    },
    runtime::RequestId,
};
use std::{collections::HashMap, io};

#[derive(Default)]
struct Rows {
    sessions: Vec<SessionView>,
    asks: Vec<AskView>,
}
pub(super) struct Views {
    rows: [HashMap<Scope, Rows>; 2],
    snapshots: [Option<Vec<ScopeState>>; 2],
    pending: Option<Vec<(bool, Server)>>,
    pending_bytes: usize,
    processes: HashMap<String, (String, Option<Vec<ProcessView>>)>,
    fleet: HashMap<String, (String, Option<(bool, FleetSummary)>)>,
    seq: u64,
    epoch: String,
}

impl Views {
    pub fn new() -> Self {
        Self {
            rows: Default::default(),
            snapshots: [None, None],
            pending: None,
            pending_bytes: 0,
            processes: HashMap::new(),
            fleet: HashMap::new(),
            seq: 0,
            epoch: uuid::Uuid::new_v4().to_string(),
        }
    }
    fn cursor(&mut self) -> Cursor {
        self.seq += 1;
        Cursor {
            seq: self.seq,
            epoch: self.epoch.clone(),
        }
    }
    fn sessions(&self, scope: &Scope) -> Vec<SessionView> {
        let mut rows: Vec<_> = self.rows[0]
            .get(scope)
            .into_iter()
            .flat_map(|r| r.sessions.iter().cloned())
            .collect();
        if let Some(new) = self.rows[1].get(scope) {
            for row in &new.sessions {
                if let Some(existing) = rows.iter_mut().find(|r| r.id == row.id) {
                    if row.detail["owned"] == true {
                        *existing = row.clone();
                    }
                } else {
                    rows.push(row.clone());
                }
            }
        }
        rows
    }
    fn asks(&self, scope: &Scope) -> Vec<AskView> {
        self.rows
            .iter()
            .filter_map(|set| set.get(scope))
            .flat_map(|r| r.asks.iter().cloned())
            .collect()
    }

    pub fn request_processes(&mut self, id: &mut String) {
        let key = uuid::Uuid::new_v4().to_string();
        let original = std::mem::replace(id, key.clone());
        self.processes.insert(key, (original, None));
    }

    /// One fleet card for the host: both engines' activity, the primary's resources.
    pub fn request_fleet(&mut self, id: &mut String) {
        let key = uuid::Uuid::new_v4().to_string();
        let original = std::mem::replace(id, key.clone());
        self.fleet.insert(key, (original, None));
    }

    pub fn subscribe(&mut self) {
        self.snapshots = [None, None];
        self.pending = Some(Vec::new());
        self.pending_bytes = 0;
    }

    pub fn incoming(
        &mut self,
        pool: &Pool,
        backend: &Backend,
        remote: bool,
        frame: Server,
    ) -> io::Result<Vec<Server>> {
        if matches!(&frame, Server::Delta { .. })
            && let Some(pending) = &mut self.pending
        {
            if self.snapshots[usize::from(remote)].is_some() {
                self.pending_bytes += serde_json::to_vec(&frame)?.len();
                if self.pending_bytes > 16 * 1024 * 1024 {
                    return Err(io::Error::other(
                        "Reconnect to refresh the conversation snapshot",
                    ));
                }
                pending.push((remote, frame));
            }
            return Ok(vec![]);
        }
        let Some(public) = self.project(pool, backend, remote, frame)? else {
            return Ok(vec![]);
        };
        if matches!(&public, Server::Snapshot { .. })
            && let Some(pending) = self.pending.take()
        {
            let mut frames = vec![public];
            for (remote, frame) in pending {
                if let Some(delta) = self.project(pool, backend, remote, frame)? {
                    frames.push(delta);
                }
            }
            return Ok(frames);
        }
        Ok(vec![public])
    }

    fn project(
        &mut self,
        pool: &Pool,
        backend: &Backend,
        remote: bool,
        mut frame: Server,
    ) -> io::Result<Option<Server>> {
        let side = usize::from(remote);
        use Server::*;
        match &mut frame {
            Opened { scope, thread, .. } => {
                let owner = if remote {
                    Slot::Secondary
                } else {
                    Slot::Primary
                };
                if pool.owners.bind(scope, "native", thread, owner)? != owner {
                    return Err(io::Error::other(
                        "Two host generations reported the same conversation",
                    ));
                }
            }
            Snapshot { scopes, .. } => {
                self.rows[side].clear();
                for s in scopes.iter_mut() {
                    if remote {
                        for ask in &mut s.asks {
                            pool.owners
                                .bind(&s.scope, "approval", &ask.token, Slot::Secondary)?;
                            ask.id = public_id(&ask.id)?;
                        }
                    }
                    self.rows[side].insert(
                        s.scope.clone(),
                        Rows {
                            sessions: s.sessions.clone(),
                            asks: s.asks.clone(),
                        },
                    );
                }
                self.snapshots[side] = Some(std::mem::take(scopes));
                if self.snapshots.iter().any(Option::is_none) {
                    return Ok(None);
                }
                let mut joined = self.snapshots[0].take().unwrap();
                for new in self.snapshots[1].take().unwrap() {
                    if let Some(old) = joined.iter_mut().find(|s| s.scope == new.scope) {
                        for (thread, timeline) in new.transcripts {
                            if !old.transcripts.contains_key(&thread)
                                || pool.owners.owner(&new.scope, "native", &thread)?
                                    == Some(Slot::Secondary)
                            {
                                old.transcripts.insert(thread, timeline);
                            }
                        }
                        if backend.admission == Slot::Secondary {
                            old.detail = new.detail;
                            old.capabilities = new.capabilities;
                            old.connection = new.connection;
                        }
                    } else {
                        joined.push(new);
                    }
                }
                for s in &mut joined {
                    s.sessions = self.sessions(&s.scope);
                    s.asks = self.asks(&s.scope);
                }
                return Ok(Some(Snapshot {
                    cursor: self.cursor(),
                    scopes: joined,
                }));
            }
            Delta {
                scope,
                changes,
                cursor,
            } => {
                let source = if remote {
                    Slot::Secondary
                } else {
                    Slot::Primary
                };
                let mut kept = Vec::with_capacity(changes.len());
                for mut change in std::mem::take(changes) {
                    let thread = match &change {
                        Change::Transcript { thread, .. }
                        | Change::Items { thread, .. }
                        | Change::Revised { thread, .. }
                        | Change::Append { thread, .. }
                        | Change::Earlier { thread, .. }
                        | Change::Older { thread, .. }
                        | Change::TimelineState { thread, .. }
                        | Change::Retired { thread }
                        | Change::Notification { thread, .. } => Some(thread),
                        Change::Session { session } => Some(&session.id),
                        Change::State { .. } if source != backend.admission => continue,
                        _ => None,
                    };
                    if let Some(id) = thread
                        && let Some(owner) = pool.owners.owner(scope, "native", id)?
                        && owner != source
                    {
                        continue;
                    }
                    match &mut change {
                        Change::Sessions { sessions } => {
                            self.rows[side].entry(scope.clone()).or_default().sessions =
                                std::mem::take(sessions);
                            *sessions = self.sessions(scope);
                        }
                        Change::Session { session } => {
                            let rows =
                                &mut self.rows[side].entry(scope.clone()).or_default().sessions;
                            if let Some(row) = rows.iter_mut().find(|r| r.id == session.id) {
                                *row = session.clone();
                            } else {
                                rows.push(session.clone());
                            }
                        }
                        Change::Asks { asks } => {
                            if remote {
                                for ask in asks.iter_mut() {
                                    pool.owners.bind(
                                        scope,
                                        "approval",
                                        &ask.token,
                                        Slot::Secondary,
                                    )?;
                                    ask.id = public_id(&ask.id)?;
                                }
                            }
                            self.rows[side].entry(scope.clone()).or_default().asks =
                                std::mem::take(asks);
                            *asks = self.asks(scope);
                        }
                        Change::Notification {
                            approval: Some(a), ..
                        } if remote => a.id = public_id(&a.id)?,
                        _ => (),
                    }
                    kept.push(change);
                }
                if kept.is_empty() {
                    return Ok(None);
                }
                *changes = kept;
                *cursor = self.cursor();
            }
            Processes { id, processes } => {
                if let Some((original, first)) = self.processes.remove(id) {
                    let Some(mut other) = first else {
                        self.processes
                            .insert(id.clone(), (original, Some(std::mem::take(processes))));
                        return Ok(None);
                    };
                    other.append(processes);
                    other.sort_by_key(|p| std::cmp::Reverse(p.started_at));
                    *processes = other;
                    *id = original;
                }
            }
            FleetSummary { id, summary } => {
                if let Some((original, first)) = self.fleet.remove(id) {
                    let Some((first_remote, mut other)) = first else {
                        self.fleet.insert(
                            id.clone(),
                            (original, Some((remote, std::mem::take(summary)))),
                        );
                        return Ok(None);
                    };
                    if first_remote {
                        std::mem::swap(summary, &mut other);
                    }
                    summary.activity.approvals += other.activity.approvals;
                    summary.activity.running += other.activity.running;
                    *id = original;
                }
            }
            Hello { .. } if remote => return Ok(None),
            _ => (),
        }
        Ok(Some(frame))
    }
}

fn public_id(id: &RequestId) -> io::Result<RequestId> {
    Ok(RequestId::Text(format!(
        "ox-update/{}",
        serde_json::to_string(id)?
    )))
}
pub(super) fn native_id(id: &RequestId) -> Option<RequestId> {
    let RequestId::Text(text) = id else {
        return None;
    };
    serde_json::from_str(text.strip_prefix("ox-update/")?).ok()
}
