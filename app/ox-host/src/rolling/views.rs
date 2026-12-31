//! A legacy client's catalog and approval list are whole-scope replacements.
//! Keep each sender's rows before projecting one list onto the public socket.
//!
//! The public cursor is this connection's own. Each public frame records the
//! engine cursors it follows, and a closed connection leaves them with the pool,
//! so a client that resumes from a public cursor resumes both engines.
use super::{Backend, Pool, ownership::Slot};
use ox_desk_core::{
    host_protocol::{
        AskView, Change, Cursor, FleetSummary, ProcessView, Scope, ScopeState, Server, SessionView,
    },
    runtime::RequestId,
};
use std::{
    collections::{HashMap, VecDeque},
    io,
    path::PathBuf,
};

#[derive(Clone, Default)]
struct Rows {
    sessions: Vec<SessionView>,
    asks: Vec<AskView>,
}

/// A scope's detail fields that both engines contribute to. A conversation is
/// archived on the engine that owns it, so the client's detail lists both
/// engines' archived threads, whichever engine's detail it holds.
#[derive(Clone, Default)]
struct Head {
    notices: [Option<String>; 2],
    archived: [Vec<String>; 2],
    /// The connection and capabilities of the engine whose detail the client holds.
    connection: String,
    capabilities: Vec<String>,
}

impl Head {
    fn notice(&self) -> serde_json::Value {
        let messages = self
            .notices
            .iter()
            .flatten()
            .map(String::as_str)
            .collect::<Vec<_>>();
        if messages.is_empty() {
            return serde_json::Value::Null;
        }
        messages.join("\n").into()
    }

    fn archived(&self) -> serde_json::Value {
        let mut all = self.archived[0].clone();
        for id in &self.archived[1] {
            if !all.contains(id) {
                all.push(id.clone());
            }
        }
        all.into()
    }
}

fn archived(detail: &serde_json::Value) -> Option<Vec<String>> {
    let value = detail.get("archived")?;
    Some(serde_json::from_value(value.clone()).unwrap_or_default())
}

/// Public frames a resuming client can name, with the engine cursors they follow.
const MARKS: usize = 1024;
/// Closed connections whose cursors a client can still resume from.
const KEPT: usize = 16;

/// What a closed connection leaves for a client that resumes from its cursor.
pub(super) struct Kept {
    epoch: String,
    seq: u64,
    engine: PathBuf,
    rows: [HashMap<Scope, Rows>; 2],
    marks: VecDeque<(u64, [Option<Cursor>; 2])>,
    sources: HashMap<(Scope, String), usize>,
    details: HashMap<Scope, usize>,
    heads: HashMap<Scope, Head>,
}

struct PendingReply<T> {
    original: String,
    first: Option<(bool, T)>,
    wait_both: bool,
}

pub(super) struct Views {
    rows: [HashMap<Scope, Rows>; 2],
    snapshots: [Option<Vec<ScopeState>>; 2],
    pending: Option<Vec<(bool, Server)>>,
    pending_bytes: usize,
    processes: HashMap<String, PendingReply<Vec<ProcessView>>>,
    fleet: HashMap<String, PendingReply<FleetSummary>>,
    seq: u64,
    epoch: String,
    /// The last engine cursor each side's emitted frames followed.
    last: [Option<Cursor>; 2],
    marks: VecDeque<(u64, [Option<Cursor>; 2])>,
    /// The engine whose timeline a thread shows. A timeline patch applies to the
    /// base its own engine sent, so the other engine's frames for it are dropped.
    sources: HashMap<(Scope, String), usize>,
    /// The engine whose scope detail the client holds. A detail patch applies
    /// to the detail its own engine sent, so the other engine's are dropped.
    details: HashMap<Scope, usize>,
    heads: HashMap<Scope, Head>,
    /// Handoff history reads this client relays, by token, with the engine
    /// that asked: the page goes back to that engine.
    relays: HashMap<String, usize>,
    /// A resume in progress: whether each side still owes its replay.
    resuming: Option<[bool; 2]>,
    /// The side that must be asked for a full snapshot, because the other one could
    /// not replay.
    pub(super) resubscribe: Option<bool>,
    /// Whether each engine (`[primary, secondary]`) advertised `git_diff_scopes` in its Hello.
    engine_git_diff_scopes: [bool; 2],
    engine_pr_watch: [bool; 2],
    engine_project_actions: [bool; 2],
    engine_transcript_search: [bool; 2],
    engine_quota_resume: [bool; 2],
    engine_execution_planner: [bool; 2],
    engine_memory_freshness: [bool; 2],
    engine_portable_task: [bool; 2],
    owner_caps: [Vec<String>; 2],
    engine_hello_seen: [bool; 2],
    remote_connected: bool,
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
            last: [None, None],
            marks: VecDeque::new(),
            sources: HashMap::new(),
            details: HashMap::new(),
            heads: HashMap::new(),
            relays: HashMap::new(),
            resuming: None,
            resubscribe: None,
            engine_git_diff_scopes: [false; 2],
            engine_pr_watch: [false; 2],
            engine_project_actions: [false; 2],
            engine_transcript_search: [false; 2],
            engine_quota_resume: [false; 2],
            engine_execution_planner: [false; 2],
            engine_memory_freshness: [false; 2],
            engine_portable_task: [false; 2],
            owner_caps: Default::default(),
            engine_hello_seen: [false; 2],
            remote_connected: false,
        }
    }

    pub fn set_engine_capabilities(&mut self, remote: bool, capabilities: &[String]) {
        let side = usize::from(remote);
        if remote {
            self.remote_connected = true;
        }
        self.engine_hello_seen[side] = true;
        self.owner_caps[side] = capabilities.to_vec();
        let has = |cap: &str| capabilities.iter().any(|c| c == cap);
        self.engine_git_diff_scopes[side] =
            has(ox_desk_core::host_protocol::GIT_DIFF_SCOPES_CAPABILITY);
        self.engine_pr_watch[side] = has(ox_desk_core::host_protocol::PR_WATCH_CAPABILITY);
        self.engine_project_actions[side] =
            has(ox_desk_core::host_protocol::PROJECT_ACTIONS_CAPABILITY);
        self.engine_transcript_search[side] =
            has(ox_desk_core::host_protocol::TRANSCRIPT_SEARCH_CAPABILITY);
        self.engine_quota_resume[side] = has(ox_desk_core::host_protocol::QUOTA_RESUME_CAPABILITY);
        self.engine_execution_planner[side] =
            has(ox_desk_core::host_protocol::EXECUTION_PLANNER_CAPABILITY);
        self.engine_memory_freshness[side] =
            has(ox_desk_core::host_protocol::MEMORY_FRESHNESS_CAPABILITY);
        self.engine_portable_task[side] =
            has(ox_desk_core::host_protocol::PORTABLE_TASK_CAPABILITY);
    }

    pub fn hello_seen(&self, slot: Slot) -> bool {
        self.engine_hello_seen[usize::from(slot == Slot::Secondary)]
    }

    pub fn supports(&self, slot: Slot, cap: &str) -> bool {
        self.owner_caps[usize::from(slot == Slot::Secondary)]
            .iter()
            .any(|c| c == cap)
    }
    pub fn supports_git_diff_scopes(&self, slot: Slot) -> bool {
        self.engine_git_diff_scopes[usize::from(slot == Slot::Secondary)]
    }

    pub fn supports_pr_watch(&self, slot: Slot) -> bool {
        self.engine_pr_watch[usize::from(slot == Slot::Secondary)]
    }

    pub fn supports_project_actions(&self, slot: Slot) -> bool {
        self.engine_project_actions[usize::from(slot == Slot::Secondary)]
    }

    pub fn supports_transcript_search(&self, slot: Slot) -> bool {
        self.engine_transcript_search[usize::from(slot == Slot::Secondary)]
    }

    pub fn supports_quota_resume(&self, slot: Slot) -> bool {
        self.engine_quota_resume[usize::from(slot == Slot::Secondary)]
    }

    pub fn supports_execution_planner(&self, slot: Slot) -> bool {
        self.engine_execution_planner[usize::from(slot == Slot::Secondary)]
    }

    pub fn supports_memory_freshness(&self, slot: Slot) -> bool {
        self.engine_memory_freshness[usize::from(slot == Slot::Secondary)]
    }

    pub fn supports_portable_task(&self, slot: Slot) -> bool {
        self.engine_portable_task[usize::from(slot == Slot::Secondary)]
    }

    fn mixed_git_diff_scopes(&self) -> bool {
        self.engine_hello_seen == [true, true]
            && self.engine_git_diff_scopes[0] != self.engine_git_diff_scopes[1]
    }

    fn mixed_pr_watch(&self) -> bool {
        self.engine_hello_seen == [true, true] && self.engine_pr_watch[0] != self.engine_pr_watch[1]
    }

    fn mixed_quota_resume(&self) -> bool {
        self.engine_hello_seen == [true, true]
            && self.engine_quota_resume[0] != self.engine_quota_resume[1]
    }

    fn mixed_execution_planner(&self) -> bool {
        self.engine_hello_seen == [true, true]
            && self.engine_execution_planner[0] != self.engine_execution_planner[1]
    }

    fn mixed_memory_freshness(&self) -> bool {
        self.engine_hello_seen == [true, true]
            && self.engine_memory_freshness[0] != self.engine_memory_freshness[1]
    }

    fn mixed_portable_task(&self) -> bool {
        self.engine_hello_seen == [true, true]
            && self.engine_portable_task[0] != self.engine_portable_task[1]
    }

    fn any_mixed_session_caps(&self) -> bool {
        self.mixed_git_diff_scopes()
            || self.mixed_pr_watch()
            || self.mixed_quota_resume()
            || self.mixed_execution_planner()
            || self.mixed_memory_freshness()
            || self.mixed_portable_task()
    }

    fn stamp_session_capabilities(
        &self,
        pool: &Pool,
        scope: &Scope,
        default_side: usize,
        mut row: SessionView,
    ) -> SessionView {
        if !self.any_mixed_session_caps() && self.owner_caps[0] == self.owner_caps[1] {
            return row;
        }
        let owner_side = match crate::runtime::canonical_scope_with_ancestor_fallback(scope.clone())
            .ok()
            .and_then(|canon| pool.owners.owner(&canon, "native", &row.id).ok().flatten())
        {
            Some(Slot::Secondary) => 1,
            Some(Slot::Primary) => 0,
            None if row.detail["owned"] == true => default_side,
            None => 0,
        };
        use ox_desk_core::host_protocol::{OUTBOX_DEDUPE, TURN_CHECKPOINTS};
        if self.engine_hello_seen[owner_side] {
            row.capabilities.retain(|c| {
                !matches!(
                    c.as_str(),
                    TURN_CHECKPOINTS
                        | OUTBOX_DEDUPE
                        | ox_desk_core::host_protocol::FLEET_CAPABILITY
                        | ox_desk_core::host_protocol::EVIDENCE_BOARD_CAPABILITY
                        | ox_desk_core::host_protocol::SIDE_CHAT_CAPABILITY
                        | ox_desk_core::host_protocol::REVIEW_GUIDE_CAPABILITY
                        | ox_desk_core::host_protocol::EXECUTION_PLANNER_CAPABILITY
                        | ox_desk_core::host_protocol::MEMORY_FRESHNESS_CAPABILITY
                        | ox_desk_core::host_protocol::PORTABLE_TASK_CAPABILITY
                ) || self.owner_caps[owner_side].contains(c)
            });
        }
        if !self.any_mixed_session_caps() {
            return row;
        }
        if !row.detail.is_object() {
            row.detail = serde_json::json!({});
        }
        if self.mixed_git_diff_scopes() {
            row.detail["git_diff_scopes"] =
                serde_json::Value::Bool(self.engine_git_diff_scopes[owner_side]);
        }
        if self.mixed_pr_watch() {
            row.detail["pr_watch"] = serde_json::Value::Bool(self.engine_pr_watch[owner_side]);
        }
        if self.mixed_quota_resume() {
            row.detail["quota_resume"] =
                serde_json::Value::Bool(self.engine_quota_resume[owner_side]);
        }
        if self.mixed_execution_planner() {
            row.detail["execution_planner"] =
                serde_json::Value::Bool(self.engine_execution_planner[owner_side]);
        }
        if self.mixed_memory_freshness() {
            row.detail["memory_freshness"] =
                serde_json::Value::Bool(self.engine_memory_freshness[owner_side]);
        }
        if self.mixed_portable_task() {
            row.detail["portable_task"] =
                serde_json::Value::Bool(self.engine_portable_task[owner_side]);
        }
        row
    }

    pub fn shared_on_peer(&self, slot: Slot, scope: &Scope, id: &str) -> bool {
        self.rows[usize::from(slot == Slot::Primary)]
            .iter()
            .any(|(other, rows)| {
                other.project == scope.project
                    && rows.sessions.iter().any(|row| {
                        (other != scope || row.id != id)
                            && row
                                .capabilities
                                .iter()
                                .any(|cap| cap == "end" || cap == "stop")
                    })
            })
    }
    fn stamp_draft(&self, backend: &Backend, scope: &Scope, caps: &mut Vec<String>) {
        let side = self.draft_git_diff_side(backend, scope);
        let cap = ox_desk_core::host_protocol::OUTBOX_DEDUPE;
        caps.retain(|c| c != cap);
        if self.owner_caps[side].iter().any(|c| c == cap) {
            caps.push(cap.into());
        }
    }
    fn draft_git_diff_side(&self, backend: &Backend, scope: &Scope) -> usize {
        usize::from(
            self.remote_connected
                && !super::bridge::primary_only(scope)
                && backend.admission == Slot::Secondary,
        )
    }
    fn cursor(&mut self) -> Cursor {
        self.seq += 1;
        if self.marks.len() == MARKS {
            self.marks.pop_front();
        }
        self.marks.push_back((self.seq, self.last.clone()));
        Cursor {
            seq: self.seq,
            epoch: self.epoch.clone(),
        }
    }
    fn sessions(&self, pool: &Pool, scope: &Scope) -> Vec<SessionView> {
        let mut rows: Vec<_> = self.rows[0]
            .get(scope)
            .into_iter()
            .flat_map(|r| {
                r.sessions
                    .iter()
                    .cloned()
                    .map(|row| self.stamp_session_capabilities(pool, scope, 0, row))
            })
            .collect();
        if let Some(new) = self.rows[1].get(scope) {
            for row in &new.sessions {
                if let Some(existing) = rows.iter_mut().find(|r| r.id == row.id) {
                    if row.detail["owned"] == true {
                        *existing = self.stamp_session_capabilities(pool, scope, 1, row.clone());
                    }
                } else {
                    rows.push(self.stamp_session_capabilities(pool, scope, 1, row.clone()));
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
        self.processes.insert(
            key,
            PendingReply {
                original,
                first: None,
                wait_both: true,
            },
        );
    }

    /// One fleet card for the host: both engines' activity, the primary's resources.
    pub fn request_fleet(&mut self, id: &mut String) {
        let key = uuid::Uuid::new_v4().to_string();
        let original = std::mem::replace(id, key.clone());
        self.fleet.insert(
            key,
            PendingReply {
                original,
                first: None,
                wait_both: true,
            },
        );
    }

    /// Release any snapshot or merged request waiting on the second engine after its
    /// connection closes, so primary-owned views and RPCs stay responsive while the
    /// bridge reconnects in the background. Returns frames to forward to the client
    /// and whether the primary must be asked for a fresh snapshot (interrupted resume).
    pub fn drop_remote(
        &mut self,
        pool: &Pool,
        backend: &Backend,
    ) -> io::Result<(Vec<Server>, bool)> {
        let was_connected = self.remote_connected;
        self.remote_connected = false;
        let mut out = Vec::new();
        let mut resubscribe_local = false;
        let mut flushed_snapshot = false;
        if self.resuming.is_some() {
            self.resuming = None;
            self.resubscribe = None;
            resubscribe_local = true;
        } else if self.pending.is_some() && self.snapshots[1].is_none() {
            self.snapshots[1] = Some(Vec::new());
            if self.snapshots[0].is_some() {
                let snapshot = self.join_snapshots(pool, backend)?;
                out.extend(self.flush_pending(pool, backend, snapshot)?);
                flushed_snapshot = true;
            }
        }
        if was_connected
            && !resubscribe_local
            && !flushed_snapshot
            && self.pending.is_none()
            && (self.any_mixed_session_caps()
                || self.supports(Slot::Primary, ox_desk_core::host_protocol::OUTBOX_DEDUPE)
                    != self.supports(Slot::Secondary, ox_desk_core::host_protocol::OUTBOX_DEDUPE))
            && backend.admission == Slot::Secondary
        {
            let scopes: Vec<(Scope, String, Vec<String>)> = self
                .heads
                .iter()
                .filter(|(scope, head)| {
                    !super::bridge::primary_only(scope) && !head.connection.is_empty()
                })
                .map(|(scope, head)| {
                    (
                        scope.clone(),
                        head.connection.clone(),
                        head.capabilities.clone(),
                    )
                })
                .collect();
            for (scope, connection, mut capabilities) in scopes {
                self.stamp_draft(backend, &scope, &mut capabilities);
                let cursor = self.cursor();
                let mut patch = serde_json::Map::new();
                if self.mixed_git_diff_scopes() {
                    patch.insert(
                        "git_diff_scopes".into(),
                        serde_json::Value::Bool(self.engine_git_diff_scopes[0]),
                    );
                }
                if self.mixed_pr_watch() {
                    patch.insert(
                        "pr_watch".into(),
                        serde_json::Value::Bool(self.engine_pr_watch[0]),
                    );
                }
                if self.mixed_quota_resume() {
                    patch.insert(
                        "quota_resume".into(),
                        serde_json::Value::Bool(self.engine_quota_resume[0]),
                    );
                }
                if self.mixed_execution_planner() {
                    patch.insert(
                        "execution_planner".into(),
                        serde_json::Value::Bool(self.engine_execution_planner[0]),
                    );
                }
                if self.mixed_memory_freshness() {
                    patch.insert(
                        "memory_freshness".into(),
                        serde_json::Value::Bool(self.engine_memory_freshness[0]),
                    );
                }
                if self.mixed_portable_task() {
                    patch.insert(
                        "portable_task".into(),
                        serde_json::Value::Bool(self.engine_portable_task[0]),
                    );
                }
                out.push(Server::Delta {
                    cursor,
                    scope,
                    changes: vec![Change::State {
                        connection,
                        capabilities,
                        detail: serde_json::Value::Object(patch),
                    }],
                });
            }
        }
        let process_keys: Vec<String> = self.processes.keys().cloned().collect();
        for key in process_keys {
            let release = matches!(
                self.processes.get(&key),
                Some(PendingReply {
                    first: Some((false, _)),
                    wait_both: true,
                    ..
                })
            );
            if release {
                if let Some(PendingReply {
                    original,
                    first: Some((_, processes)),
                    ..
                }) = self.processes.remove(&key)
                {
                    out.push(Server::Processes {
                        id: original,
                        processes,
                    });
                }
            } else if let Some(entry) = self.processes.get_mut(&key)
                && entry.first.is_none()
            {
                entry.wait_both = false;
            }
        }
        let fleet_keys: Vec<String> = self.fleet.keys().cloned().collect();
        for key in fleet_keys {
            let release = matches!(
                self.fleet.get(&key),
                Some(PendingReply {
                    first: Some((false, _)),
                    wait_both: true,
                    ..
                })
            );
            if release {
                if let Some(PendingReply {
                    original,
                    first: Some((_, summary)),
                    ..
                }) = self.fleet.remove(&key)
                {
                    out.push(Server::FleetSummary {
                        id: original,
                        summary,
                    });
                }
            } else if let Some(entry) = self.fleet.get_mut(&key)
                && entry.first.is_none()
            {
                entry.wait_both = false;
            }
        }
        Ok((out, resubscribe_local))
    }

    /// A full subscription. Without the second engine, its last rows stay listed
    /// and the primary's snapshot is sent alone.
    pub fn subscribe(&mut self, remote: bool) {
        self.remote_connected = remote;
        self.snapshots = [None, if remote { None } else { Some(Vec::new()) }];
        self.pending = Some(Vec::new());
        self.pending_bytes = 0;
        self.resuming = None;
        self.resubscribe = None;
    }

    /// The engine that asked this client to relay the handoff read `token`.
    pub fn relay_side(&mut self, token: &str) -> Slot {
        match self.relays.remove(token) {
            Some(1) => Slot::Secondary,
            _ => Slot::Primary,
        }
    }

    /// The engine whose detail of `scope` the client holds.
    pub fn detail_side(&self, scope: &Scope) -> Option<Slot> {
        let side = self.details.get(scope).or_else(|| {
            let canonical =
                crate::runtime::canonical_scope_with_ancestor_fallback(scope.clone()).ok()?;
            self.details.get(&canonical)
        })?;
        Some(if *side == 1 {
            Slot::Secondary
        } else {
            Slot::Primary
        })
    }

    /// Take over a closed connection's numbering when `after` is one of its
    /// public cursors and the same engines serve. The engine cursors to resume
    /// each side from, `None` for a side that has to send a snapshot.
    pub fn resume(
        &mut self,
        pool: &Pool,
        backend: &Backend,
        after: &Cursor,
    ) -> Option<[Option<Cursor>; 2]> {
        let mut kept = pool.resumable.lock().unwrap_or_else(|p| p.into_inner());
        let index = kept
            .iter()
            .position(|k| k.epoch == after.epoch && k.engine == backend.socket)?;
        let cursors = kept[index]
            .marks
            .iter()
            .find(|(seq, _)| *seq == after.seq)?
            .1
            .clone();
        if cursors.iter().any(Option::is_none) {
            return None;
        }
        let entry = kept.remove(index)?;
        self.epoch = entry.epoch;
        self.seq = entry.seq;
        self.rows = entry.rows;
        self.marks = entry.marks;
        self.sources = entry.sources;
        self.details = entry.details;
        self.heads = entry.heads;
        self.last = cursors.clone();
        self.snapshots = [None, None];
        self.pending = None;
        self.resuming = Some([true, true]);
        self.resubscribe = None;
        Some(cursors)
    }

    /// Leave this connection's cursors for a client that reconnects.
    pub fn keep(self, pool: &Pool, backend: &Backend) {
        if self.marks.is_empty() || self.resuming.is_some() || self.pending.is_some() {
            return;
        }
        let mut kept = pool.resumable.lock().unwrap_or_else(|p| p.into_inner());
        if kept.len() == KEPT {
            kept.pop_front();
        }
        kept.push_back(Kept {
            epoch: self.epoch,
            seq: self.seq,
            engine: backend.socket.clone(),
            rows: self.rows,
            marks: self.marks,
            sources: self.sources,
            details: self.details,
            heads: self.heads,
        });
    }

    pub fn incoming(
        &mut self,
        pool: &Pool,
        backend: &Backend,
        remote: bool,
        frame: Server,
    ) -> io::Result<Vec<Server>> {
        let side = usize::from(remote);
        if let Some(waiting) = &mut self.resuming {
            match &frame {
                // A side that cannot replay sends a snapshot. The client then needs
                // a full one, so the other side is asked for its snapshot too.
                Server::Snapshot { .. } => {
                    self.snapshots = [None, None];
                    self.pending = Some(Vec::new());
                    self.pending_bytes = 0;
                    self.resuming = None;
                    self.resubscribe = Some(!remote);
                }
                // Each engine ends its replay with an empty delta at its cursor.
                Server::Delta { changes, .. } if changes.is_empty() && waiting[side] => {
                    waiting[side] = false;
                    if let Server::Delta { cursor, .. } = &frame {
                        self.last[side] = Some(cursor.clone());
                    }
                    if waiting.iter().any(|w| *w) {
                        return Ok(vec![]);
                    }
                    self.resuming = None;
                    let Server::Delta { scope, .. } = frame else {
                        unreachable!()
                    };
                    return Ok(vec![Server::Delta {
                        cursor: self.cursor(),
                        scope,
                        changes: vec![],
                    }]);
                }
                _ => (),
            }
        }
        if matches!(&frame, Server::Delta { .. })
            && let Some(pending) = &mut self.pending
        {
            if self.snapshots[side].is_some() {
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
        if matches!(&public, Server::Snapshot { .. }) {
            return self.flush_pending(pool, backend, public);
        }
        Ok(vec![public])
    }

    fn flush_pending(
        &mut self,
        pool: &Pool,
        backend: &Backend,
        public: Server,
    ) -> io::Result<Vec<Server>> {
        let Some(pending) = self.pending.take() else {
            return Ok(vec![public]);
        };
        self.pending_bytes = 0;
        let mut frames = vec![public];
        for (remote, frame) in pending {
            if let Some(delta) = self.project(pool, backend, remote, frame)? {
                frames.push(delta);
            }
        }
        Ok(frames)
    }

    fn join_snapshots(&mut self, pool: &Pool, backend: &Backend) -> io::Result<Server> {
        self.sources.clear();
        self.details.clear();
        let mut joined = self.snapshots[0].take().unwrap();
        for s in &joined {
            self.details.insert(s.scope.clone(), 0);
            for thread in s.transcripts.keys() {
                self.sources.insert((s.scope.clone(), thread.clone()), 0);
            }
        }
        for new in self.snapshots[1].take().unwrap() {
            if let Some(old) = joined.iter_mut().find(|s| s.scope == new.scope) {
                for (thread, timeline) in new.transcripts {
                    if !old.transcripts.contains_key(&thread)
                        || pool.owners.owner(&new.scope, "native", &thread)?
                            == Some(Slot::Secondary)
                    {
                        self.sources.insert((new.scope.clone(), thread.clone()), 1);
                        old.transcripts.insert(thread, timeline);
                    }
                }
                // Queue entries are keyed by their owning thread. Keep both
                // maps even when admission switches the rest of the detail.
                let mut queues = old
                    .detail
                    .get("prompt_queue")
                    .and_then(|v| v.as_object())
                    .cloned()
                    .unwrap_or_default();
                if let Some(other) = new.detail.get("prompt_queue").and_then(|v| v.as_object()) {
                    queues.extend(other.clone());
                }
                if backend.admission == Slot::Secondary {
                    self.details.insert(new.scope.clone(), 1);
                    old.detail = new.detail;
                    old.capabilities = new.capabilities;
                    old.connection = new.connection;
                }
                if !queues.is_empty() {
                    old.detail["prompt_queue"] = queues.into();
                }
            } else {
                for thread in new.transcripts.keys() {
                    self.sources.insert((new.scope.clone(), thread.clone()), 1);
                }
                self.details.insert(new.scope.clone(), 1);
                joined.push(new);
            }
        }
        for s in &mut joined {
            self.stamp_draft(backend, &s.scope, &mut s.capabilities);
            s.sessions = self.sessions(pool, &s.scope);
            s.asks = self.asks(&s.scope);
            let head = self.heads.entry(s.scope.clone()).or_default();
            head.connection = s.connection.clone();
            head.capabilities = s.capabilities.clone();
            if head.notices.iter().any(Option::is_some) {
                s.detail["notice"] = head.notice();
            }
            if head.archived.iter().any(|a| !a.is_empty()) {
                s.detail["archived"] = head.archived();
            }
            if self.any_mixed_session_caps() {
                if !s.detail.is_object() {
                    s.detail = serde_json::json!({});
                }
                let draft_side = self.draft_git_diff_side(backend, &s.scope);
                if self.mixed_git_diff_scopes() {
                    s.detail["git_diff_scopes"] =
                        serde_json::Value::Bool(self.engine_git_diff_scopes[draft_side]);
                }
                if self.mixed_pr_watch() {
                    s.detail["pr_watch"] =
                        serde_json::Value::Bool(self.engine_pr_watch[draft_side]);
                }
                if self.mixed_quota_resume() {
                    s.detail["quota_resume"] =
                        serde_json::Value::Bool(self.engine_quota_resume[draft_side]);
                }
                if self.mixed_execution_planner() {
                    s.detail["execution_planner"] =
                        serde_json::Value::Bool(self.engine_execution_planner[draft_side]);
                }
                if self.mixed_memory_freshness() {
                    s.detail["memory_freshness"] =
                        serde_json::Value::Bool(self.engine_memory_freshness[draft_side]);
                }
                if self.mixed_portable_task() {
                    s.detail["portable_task"] =
                        serde_json::Value::Bool(self.engine_portable_task[draft_side]);
                }
            }
        }
        Ok(Server::Snapshot {
            cursor: self.cursor(),
            scopes: joined,
        })
    }

    fn project(
        &mut self,
        pool: &Pool,
        backend: &Backend,
        remote: bool,
        mut frame: Server,
    ) -> io::Result<Option<Server>> {
        let side = usize::from(remote);
        let tracking = pool.tracking();
        use Server::*;
        match &mut frame {
            Opened { id, scope, thread } => {
                let owner = if remote {
                    Slot::Secondary
                } else {
                    Slot::Primary
                };
                if tracking && pool.owners.bind(scope, "native", thread, owner)? != owner {
                    // The client keeps its connection; this request failed.
                    return Ok(Some(Error {
                        id: Some(std::mem::take(id)),
                        message: "Two host releases reported the same conversation. Try again."
                            .into(),
                    }));
                }
                self.sources.insert((scope.clone(), thread.clone()), side);
            }
            Snapshot { scopes, cursor } => {
                self.last[side] = Some(cursor.clone());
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
                    let head = self.heads.entry(s.scope.clone()).or_default();
                    head.notices[side] = s.detail["notice"].as_str().map(str::to_owned);
                    head.archived[side] = archived(&s.detail).unwrap_or_default();
                }
                self.snapshots[side] = Some(std::mem::take(scopes));
                if self.snapshots.iter().any(Option::is_none) {
                    return Ok(None);
                }
                return Ok(Some(self.join_snapshots(pool, backend)?));
            }
            Delta {
                scope,
                changes,
                cursor,
            } => {
                self.last[side] = Some(cursor.clone());
                if changes.is_empty() {
                    *cursor = self.cursor();
                    return Ok(Some(frame));
                }
                let source = if remote {
                    Slot::Secondary
                } else {
                    Slot::Primary
                };
                let mut kept = Vec::with_capacity(changes.len());
                for mut change in std::mem::take(changes) {
                    if let Change::State {
                        connection,
                        capabilities,
                        detail,
                    } = &mut change
                    {
                        self.stamp_draft(backend, scope, capabilities);
                        let head = self.heads.entry(scope.clone()).or_default();
                        let ours = archived(detail);
                        let notice = detail.get("notice").is_some();
                        if notice {
                            head.notices[side] = detail["notice"].as_str().map(str::to_owned);
                            detail["notice"] = head.notice();
                        }
                        if let Some(ours) = &ours {
                            head.archived[side] = ours.clone();
                        }
                        if *self.details.entry(scope.clone()).or_insert(side) == side {
                            head.connection = connection.clone();
                            head.capabilities = capabilities.clone();
                            if ours.is_some() {
                                detail["archived"] = head.archived();
                            }
                            if self.any_mixed_session_caps() {
                                if !detail.is_object() {
                                    *detail = serde_json::json!({});
                                }
                                let draft_side = self.draft_git_diff_side(backend, scope);
                                if self.mixed_git_diff_scopes() {
                                    detail["git_diff_scopes"] = serde_json::Value::Bool(
                                        self.engine_git_diff_scopes[draft_side],
                                    );
                                }
                                if self.mixed_pr_watch() {
                                    detail["pr_watch"] =
                                        serde_json::Value::Bool(self.engine_pr_watch[draft_side]);
                                }
                                if self.mixed_quota_resume() {
                                    detail["quota_resume"] = serde_json::Value::Bool(
                                        self.engine_quota_resume[draft_side],
                                    );
                                }
                                if self.mixed_execution_planner() {
                                    detail["execution_planner"] = serde_json::Value::Bool(
                                        self.engine_execution_planner[draft_side],
                                    );
                                }
                                if self.mixed_memory_freshness() {
                                    detail["memory_freshness"] = serde_json::Value::Bool(
                                        self.engine_memory_freshness[draft_side],
                                    );
                                }
                                if self.mixed_portable_task() {
                                    detail["portable_task"] = serde_json::Value::Bool(
                                        self.engine_portable_task[draft_side],
                                    );
                                }
                            }
                        } else if (notice || ours.is_some() || detail.get("prompt_queue").is_some())
                            && !head.connection.is_empty()
                        {
                            // Forward per-thread merge patches, including null removals.
                            let mut shared = serde_json::json!({});
                            if ours.is_some() {
                                shared["archived"] = head.archived();
                            }
                            if notice {
                                shared["notice"] = detail["notice"].take();
                            }
                            if let Some(queue) = detail.get_mut("prompt_queue") {
                                shared["prompt_queue"] = queue.take();
                            }
                            change = Change::State {
                                connection: head.connection.clone(),
                                capabilities: head.capabilities.clone(),
                                detail: shared,
                            };
                        } else {
                            continue;
                        }
                    }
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
                        _ => None,
                    };
                    if let Some(id) = thread {
                        let key = (scope.clone(), id.clone());
                        let owner = pool.owners.owner(scope, "native", id)?;
                        let shown = match owner {
                            Some(owner) => owner == source,
                            // A transcript replaces the thread's base; anything else
                            // follows the engine whose base the client holds.
                            None => match change {
                                Change::Transcript { .. } => {
                                    self.sources.insert(key, side);
                                    true
                                }
                                _ => *self.sources.entry(key).or_insert(side) == side,
                            },
                        };
                        if !shown {
                            continue;
                        }
                    }
                    match &mut change {
                        Change::Sessions { sessions } => {
                            self.rows[side].entry(scope.clone()).or_default().sessions =
                                std::mem::take(sessions);
                            *sessions = self.sessions(pool, scope);
                        }
                        // Both engines list a journal both can read. Each engine's row is
                        // kept, and the client gets the row the merged list shows.
                        Change::Session { session } => {
                            let rows =
                                &mut self.rows[side].entry(scope.clone()).or_default().sessions;
                            if let Some(row) = rows.iter_mut().find(|r| r.id == session.id) {
                                *row = session.clone();
                            } else {
                                rows.push(session.clone());
                            }
                            if let Some(shown) = self
                                .sessions(pool, scope)
                                .into_iter()
                                .find(|r| r.id == session.id)
                            {
                                *session = shown;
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
                if let Some(entry) = self.processes.remove(id) {
                    if !entry.wait_both {
                        *id = entry.original;
                    } else {
                        let Some((_, mut other)) = entry.first else {
                            self.processes.insert(
                                id.clone(),
                                PendingReply {
                                    original: entry.original,
                                    first: Some((remote, std::mem::take(processes))),
                                    wait_both: true,
                                },
                            );
                            return Ok(None);
                        };
                        other.append(processes);
                        other.sort_by_key(|p| std::cmp::Reverse(p.started_at));
                        *processes = other;
                        *id = entry.original;
                    }
                }
            }
            FleetSummary { id, summary } => {
                if let Some(entry) = self.fleet.remove(id) {
                    if !entry.wait_both {
                        *id = entry.original;
                    } else {
                        let Some((first_remote, mut other)) = entry.first else {
                            self.fleet.insert(
                                id.clone(),
                                PendingReply {
                                    original: entry.original,
                                    first: Some((remote, std::mem::take(summary))),
                                    wait_both: true,
                                },
                            );
                            return Ok(None);
                        };
                        if first_remote {
                            std::mem::swap(summary, &mut other);
                        }
                        summary.activity.approvals += other.activity.approvals;
                        summary.activity.running += other.activity.running;
                        *id = entry.original;
                    }
                }
            }
            Hello { capabilities, .. } => {
                self.set_engine_capabilities(remote, capabilities);
                if remote {
                    return Ok(None);
                }
                for cap in [
                    ox_desk_core::host_protocol::TURN_CHECKPOINTS,
                    ox_desk_core::host_protocol::FLEET_CAPABILITY,
                    ox_desk_core::host_protocol::EVIDENCE_BOARD_CAPABILITY,
                    ox_desk_core::host_protocol::SIDE_CHAT_CAPABILITY,
                    ox_desk_core::host_protocol::REVIEW_GUIDE_CAPABILITY,
                    ox_desk_core::host_protocol::OUTBOX_DEDUPE,
                    ox_desk_core::host_protocol::SECRET_REQUEST_CAPABILITY,
                ] {
                    if self.supports(Slot::Secondary, cap) && !capabilities.iter().any(|c| c == cap)
                    {
                        capabilities.push(cap.into());
                    }
                }
                for (flags, cap) in [
                    (
                        self.engine_git_diff_scopes,
                        ox_desk_core::host_protocol::GIT_DIFF_SCOPES_CAPABILITY,
                    ),
                    (
                        self.engine_pr_watch,
                        ox_desk_core::host_protocol::PR_WATCH_CAPABILITY,
                    ),
                    (
                        self.engine_project_actions,
                        ox_desk_core::host_protocol::PROJECT_ACTIONS_CAPABILITY,
                    ),
                    (
                        self.engine_transcript_search,
                        ox_desk_core::host_protocol::TRANSCRIPT_SEARCH_CAPABILITY,
                    ),
                    (
                        self.engine_quota_resume,
                        ox_desk_core::host_protocol::QUOTA_RESUME_CAPABILITY,
                    ),
                    (
                        self.engine_execution_planner,
                        ox_desk_core::host_protocol::EXECUTION_PLANNER_CAPABILITY,
                    ),
                    (
                        self.engine_memory_freshness,
                        ox_desk_core::host_protocol::MEMORY_FRESHNESS_CAPABILITY,
                    ),
                    (
                        self.engine_portable_task,
                        ox_desk_core::host_protocol::PORTABLE_TASK_CAPABILITY,
                    ),
                ] {
                    if flags.iter().any(|&b| b) && !capabilities.iter().any(|c| c == cap) {
                        capabilities.push(cap.into());
                    }
                }
            }
            RelayHandoffRead { token, .. } => {
                // A read that is never answered expires on its engine.
                if self.relays.len() >= 256 {
                    self.relays.clear();
                }
                self.relays.insert(token.clone(), side);
            }
            _ => (),
        }
        Ok(Some(frame))
    }
}

/// The second engine's approval IDs, distinct from the primary's. A text ID keeps
/// its beginning, which clients read: `ox-yolo-` marks a YOLO acceptance.
const MARK: &str = "#ox-update";
fn public_id(id: &RequestId) -> io::Result<RequestId> {
    Ok(RequestId::Text(match id {
        RequestId::Text(text) => format!("{text}{MARK}"),
        other => format!("ox-update/{}", serde_json::to_string(other)?),
    }))
}
#[cfg(test)]
pub(super) fn public_id_for_test(id: &RequestId) -> RequestId {
    public_id(id).unwrap()
}
pub(super) fn native_id(id: &RequestId) -> Option<RequestId> {
    let RequestId::Text(text) = id else {
        return None;
    };
    if let Some(native) = text.strip_suffix(MARK) {
        return Some(RequestId::Text(native.to_owned()));
    }
    serde_json::from_str(text.strip_prefix("ox-update/")?).ok()
}
