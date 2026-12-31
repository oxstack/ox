use ox_desk_core::host_protocol::{Scope, ScopeState, SessionResult, SessionView};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
pub(crate) struct Owned {
    #[serde(default, skip_serializing_if = "crate::routines::Routines::is_empty")]
    pub(crate) routines: crate::routines::Routines,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) forwarded: std::collections::BTreeMap<u64, crate::engine::forwarding::Job>,
    pub(crate) scopes: Vec<SavedScope>,
    #[serde(default)]
    pub(crate) worker_notices: crate::worker_notices::Notices,
    pub(crate) reserved: u64,
    /// Sessions whose YOLO grant covers their workers' and handoffs' YOLO starts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) grants: Vec<Grant>,
    /// Sessions the operator let run commands on linked hosts without
    /// asking. Their workers inherit it, like the YOLO grant.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) shell_grants: Vec<Grant>,
    /// Children waiting for the operator to accept YOLO. Only their stamps: the
    /// task stays in memory, so a new epoch retires them as declined.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) asking: Vec<ox_desk_core::origin::Origin>,
    /// Jobs that never became sessions, so their parent can still read why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) outcomes: Vec<Outcome>,
    /// Handoffs started but not yet confirmed, and recent failures.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) handoffs: Vec<HandoffRecord>,
    /// Context windows stock clients reported, by route and model, newest last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) windows: Vec<Window>,
}
impl Owned {
    /// Take over the records of a retired engine that served the same host with its
    /// own ledger. Applying it twice changes nothing, so an interrupted takeover
    /// can run again. Work the other engine still tracks for another host keeps it
    /// from being taken: its forwarded workers report to that ledger's numbers.
    pub(crate) fn absorb(&mut self, other: Owned) -> Result<(), String> {
        if !other.forwarded.is_empty() {
            return Err("a worker runs on a linked host".into());
        }
        if !other.routines.is_empty() {
            return Err("it keeps its own routines".into());
        }
        self.worker_notices.absorb(other.worker_notices)?;
        for theirs in other.scopes {
            match self.scopes.iter_mut().find(|s| s.scope == theirs.scope) {
                Some(ours) => {
                    for session in theirs.sessions {
                        if !ours.sessions.iter().any(|s| s.id == session.id) {
                            ours.sessions.push(session);
                        }
                    }
                    ours.sessions.sort_by(|a, b| a.id.cmp(&b.id));
                }
                None => self.scopes.push(SavedScope {
                    pending: Vec::new(),
                    ..theirs
                }),
            }
        }
        for (ours, theirs) in [
            (&mut self.grants, other.grants),
            (&mut self.shell_grants, other.shell_grants),
        ] {
            for grant in theirs {
                if !ours.contains(&grant) {
                    ours.push(grant);
                }
            }
        }
        // A YOLO request the retired engine was asking: the next start declines it
        // with the primary's own, so its parent learns why.
        for origin in other.asking {
            if !self.asking.contains(&origin) {
                self.asking.push(origin);
            }
        }
        for outcome in other.outcomes {
            if !self.outcomes.contains(&outcome) {
                self.outcomes.push(outcome);
            }
        }
        for handoff in other.handoffs {
            if !self.handoffs.iter().any(|h| h.id == handoff.id) {
                self.handoffs.push(handoff);
            }
        }
        for window in other.windows {
            record_window(&mut self.windows, window);
        }
        Ok(())
    }
    pub(crate) fn record_outcome(&mut self, outcome: Outcome) {
        self.worker_notices
            .observe(&outcome.origin, &outcome.status, &outcome.message);
        self.outcomes.push(outcome);
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Window {
    pub(crate) route: ox_desk_core::runtime::Route,
    pub(crate) model: Option<String>,
    pub(crate) tokens: u64,
}
/// At most this many reported windows are kept.
pub(crate) const WINDOWS: usize = 64;

/// Record a reported window, replacing the same route and model and keeping it newest.
pub(crate) fn record_window(windows: &mut Vec<Window>, window: Window) {
    if windows.last() == Some(&window) {
        return;
    }
    windows.retain(|w| !(w.route == window.route && w.model == window.model));
    windows.push(window);
    let excess = windows.len().saturating_sub(WINDOWS);
    windows.drain(..excess);
}

/// Maximum context window accepted from an observed runtime report for handoff
/// budgeting, so a bogus report cannot request an unbounded allocation.
pub(crate) const MAX_HANDOFF_CONTEXT: u64 = 2_000_000;

/// An API handoff names its model (and may also have a catalog window).
/// Subscription handoffs use the tightest observed context window for that route
/// (up to `MAX_HANDOFF_CONTEXT`), falling back to `DEFAULT_CONTEXT` only when no
/// window has been observed yet.
pub(crate) fn handoff_window(
    windows: &[Window],
    route: &ox_desk_core::runtime::Route,
    catalog: Option<u64>,
) -> Option<u64> {
    let reports = windows.iter().filter(|w| &w.route == route && w.tokens > 0);
    if let ox_desk_core::runtime::Billing::Api(alias) = &route.billing {
        let matched = reports
            .clone()
            .filter(|w| w.model.as_ref() == Some(alias))
            .map(|w| w.tokens);
        if let Some(limit) = matched.chain(catalog.filter(|&n| n > 0)).min() {
            return Some(limit);
        }
    }
    reports
        .map(|w| w.tokens)
        .min()
        .map(|limit| limit.min(MAX_HANDOFF_CONTEXT))
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Grant {
    pub(crate) scope: Scope,
    pub(crate) session: String,
    /// Unix seconds when the grant was given. Grants saved before this field existed read
    /// as 0 and are therefore expired.
    #[serde(default)]
    pub(crate) granted_at: i64,
}
/// How long a session's YOLO grant lasts.
pub(crate) const GRANT_SECS: i64 = 12 * 60 * 60;
impl Grant {
    pub(crate) fn expires_at(&self) -> i64 {
        self.granted_at.saturating_add(GRANT_SECS)
    }
    pub(crate) fn live(&self, now: i64) -> bool {
        now < self.expires_at()
    }
}
pub(crate) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) struct Outcome {
    pub(crate) origin: ox_desk_core::origin::Origin,
    /// `declined` or `failed`.
    pub(crate) status: String,
    pub(crate) message: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) struct HandoffRecord {
    pub(crate) id: String,
    pub(crate) target: Scope,
    /// The stamp the target receives. References only, no message text.
    pub(crate) origin: ox_desk_core::origin::Origin,
    /// `starting` until the target's first turn is sent, then removed, or `failed`.
    pub(crate) status: String,
    #[serde(default)]
    pub(crate) message: Option<String>,
}
/// At most this many outcomes and failed handoffs are kept.
pub(crate) const KEPT: usize = 256;
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct SavedScope {
    pub(crate) scope: Scope,
    pub(crate) sessions: Vec<SavedSession>,
    // Tokens suffice to retire old approvals. No commands or tool arguments on disk.
    pub(crate) pending: Vec<String>,
}
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct SavedSession {
    id: String,
    title: String,
    parent: Option<String>,
    updated_at: i64,
    active: bool,
    #[serde(default)]
    worker: bool,
    /// The immutable worker stamp. No task, prompt or result is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<ox_desk_core::origin::Origin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    marks: Option<crate::workers::Marks>,
    /// The access mode a Claude session had, so the send that resumes it after a reap
    /// starts it the same way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    access: Option<ox_desk_core::runtime::Access>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    requested_resume_access: Option<ox_desk_core::runtime::Access>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_result: Option<SessionResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    memory_attachment: Option<ox_desk_core::memory::Attachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    memory_activity: Vec<ox_desk_core::memory::Activity>,
}
impl SavedSession {
    pub(crate) fn transcript_meta(&self) -> (String, String, Option<String>, bool, i64) {
        let (worker, parent) =
            self.origin
                .as_ref()
                .map_or((self.worker, self.parent.clone()), |origin| {
                    (
                        origin.is_worker(),
                        origin
                            .local_catalog_parent()
                            .map(str::to_owned)
                            .or_else(|| self.parent.clone()),
                    )
                });
        (
            self.id.clone(),
            self.title.clone(),
            parent,
            worker,
            self.updated_at,
        )
    }
}

impl SavedScope {
    pub(crate) fn from_state(s: &ScopeState) -> Self {
        let mut sessions: Vec<_> = s
            .sessions
            .iter()
            .filter(|r| {
                r.detail["owned"] == true || r.parent.is_some() || !r.detail["origin"].is_null()
            })
            .map(|r| {
                let access = |key: &str| {
                    serde_json::from_value::<Option<ox_desk_core::runtime::Access>>(
                        r.detail[key].clone(),
                    )
                    .ok()
                    .flatten()
                };
                SavedSession {
                    id: r.id.clone(),
                    title: r.title.chars().take(192).collect(),
                    parent: r.parent.clone(),
                    updated_at: r.updated_at,
                    active: matches!(
                        r.status.as_str(),
                        "running" | "needs_input" | "interrupted" | "Last seen running"
                    ),
                    worker: r.detail["worker"] == true,
                    origin: serde_json::from_value(r.detail["origin"].clone()).ok(),
                    marks: serde_json::from_value(r.detail["worker_marks"].clone()).ok(),
                    access: access("access").or_else(|| access("resume_access")),
                    requested_resume_access: access("requested_resume_access"),
                    last_result: r.last_result(),
                    memory_attachment: serde_json::from_value(
                        r.detail["memory_attachment"].clone(),
                    )
                    .ok(),
                    memory_activity: serde_json::from_value(r.detail["memory_activity"].clone())
                        .unwrap_or_default(),
                }
            })
            .collect();
        sessions.sort_by(|a, b| a.id.cmp(&b.id));
        let mut pending: Vec<_> = s.asks.iter().map(|a| a.token.clone()).collect();
        pending.sort();
        Self {
            scope: s.scope.clone(),
            sessions,
            pending,
        }
    }
    pub(crate) fn origins(
        &self,
    ) -> impl Iterator<Item = (&str, ox_desk_core::origin::Origin, crate::workers::Marks)> {
        self.sessions.iter().filter_map(|s| {
            Some((
                s.id.as_str(),
                s.origin.clone()?,
                s.marks.clone().unwrap_or_default(),
            ))
        })
    }
    pub(crate) fn recover(&self) -> ScopeState {
        ScopeState {
            scope: self.scope.clone(),
            connection: "disconnected".into(),
            capabilities: vec![],
            asks: vec![],
            transcripts: Default::default(),
            detail: serde_json::json!({"retired_approvals":self.pending.len()}),
            sessions: self
                .sessions
                .iter()
                .map(|s| {
                    let (worker, parent) = s
                        .origin
                        .as_ref()
                        .map_or((s.worker, s.parent.as_deref()), |origin| {
                            (origin.is_worker(), origin.local_catalog_parent())
                        });
                    let mut detail = serde_json::json!({
                        "owned": true,
                        "recovered": true,
                        "worker": worker,
                        "origin": s.origin,
                        "worker_marks": s.marks,
                        "resume_access": s.requested_resume_access.or(s.access),
                        "requested_resume_access": s.requested_resume_access,
                    });
                    use ox_desk_core::runtime::{Access, Runtime};
                    let runtime = self.scope.route.runtime;
                    let can_choose_access = s.parent.is_none()
                        && matches!(runtime, Runtime::Codex | Runtime::Antigravity);
                    if can_choose_access && runtime == Runtime::Antigravity {
                        detail["access_choices"] = serde_json::json!(Access::choices(runtime));
                    }
                    if let Some(attachment) = &s.memory_attachment {
                        detail["memory_attachment"] = serde_json::json!(attachment);
                    }
                    if !s.memory_activity.is_empty() {
                        detail["memory_activity"] =
                            ox_desk_core::memory::project_activity(&s.memory_activity);
                    }
                    if let Some(result) = &s.last_result {
                        detail["last_result"] = serde_json::json!(result);
                    }
                    SessionView {
                        id: s.id.clone(),
                        title: s.title.clone(),
                        parent: parent.map(str::to_owned),
                        updated_at: s.updated_at,
                        status: if s.active { "interrupted" } else { "idle" }.into(),
                        // No process is open, so the thread shows Ended and a send reopens it.
                        capabilities: {
                            let mut caps = vec![
                                "open".into(),
                                "send".into(),
                                "ended".into(),
                                "attach_file".into(),
                            ];
                            if can_choose_access {
                                caps.push("access".into());
                            }
                            // Images stay attachable to a thread a send reopens.
                            if matches!(
                                self.scope.route.runtime,
                                ox_desk_core::runtime::Runtime::Codex
                                    | ox_desk_core::runtime::Runtime::Antigravity
                            ) {
                                caps.push("attach_image".into());
                            }
                            caps
                        },
                        detail,
                    }
                })
                .collect(),
            synced: Default::default(),
        }
    }
}

/// The session ledger file in the host state directory.
pub(crate) const LEDGER: &str = "ownership-v1.json";
/// Rollback-safe sidecar for routine gate outcomes and preflight state so
/// `ownership-v1.json` stays valid on older releases (`ff7978a4`) and gate state
/// survives an older release rewriting `ownership-v1.json`.
pub(crate) const ROUTINE_GATES_SIDECAR: &str = "routine-gates-v1.json";
/// Inline revision stamp written onto `RoutineDefinition` objects in `ownership-v1.json`.
/// Older releases (`ff7978a4`) ignore unknown fields when reading `ownership-v1.json` and
/// strip them on rewrite, letting `Ledger::open` distinguish gate-aware commits from
/// legacy rewrites without ever writing uncommitted revisions ahead of `ownership-v1.json`.
const STEPS_AWARE_REVISION_FIELD: &str = "steps_aware_revision";
const GATE_AWARE_REVISION_FIELD: &str = "gate_aware_revision";

#[derive(Clone, Debug, Default)]
struct RevisionMarkers {
    definitions: BTreeMap<String, u64>,
    revisions: BTreeMap<String, BTreeMap<usize, u64>>,
    runs: BTreeMap<usize, u64>,
}

impl RevisionMarkers {
    fn capture(json: &Value, field: &str) -> Self {
        let mut markers = Self::default();
        if let Some(defs) = json
            .pointer("/routines/definitions")
            .and_then(Value::as_object)
        {
            for (id, val) in defs {
                if let Some(rev) = val.get(field).and_then(Value::as_u64) {
                    markers.definitions.insert(id.clone(), rev);
                }
            }
        }
        if let Some(revs_map) = json
            .pointer("/routines/revisions")
            .and_then(Value::as_object)
        {
            for (id, val) in revs_map {
                if let Some(arr) = val.as_array() {
                    let mut by_idx = BTreeMap::new();
                    for (idx, item) in arr.iter().enumerate() {
                        if let Some(rev) = item.get(field).and_then(Value::as_u64) {
                            by_idx.insert(idx, rev);
                        }
                    }
                    if !by_idx.is_empty() {
                        markers.revisions.insert(id.clone(), by_idx);
                    }
                }
            }
        }
        if let Some(runs) = json.pointer("/routines/runs").and_then(Value::as_array) {
            for (idx, entry) in runs.iter().enumerate() {
                if let Some(rev) = entry
                    .get("definition")
                    .and_then(|def| def.get(field))
                    .and_then(Value::as_u64)
                {
                    markers.runs.insert(idx, rev);
                }
            }
        }
        markers
    }

    fn definition_is_aware(
        &self,
        routine_id: &str,
        def: &ox_desk_core::routines::RoutineDefinition,
    ) -> bool {
        self.definitions.get(routine_id) == Some(&def.revision)
    }

    fn revision_is_aware(
        &self,
        routine_id: &str,
        idx: usize,
        def: &ox_desk_core::routines::RoutineDefinition,
    ) -> bool {
        self.revisions
            .get(routine_id)
            .and_then(|by_idx| by_idx.get(&idx))
            == Some(&def.revision)
    }

    fn run_definition_is_aware(
        &self,
        idx: usize,
        def: &ox_desk_core::routines::RoutineDefinition,
    ) -> bool {
        self.runs.get(&idx) == Some(&def.revision)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct RoutineGatesSidecar {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    definitions: BTreeMap<String, BTreeMap<u64, RevisionGateRecord>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    runs: BTreeMap<String, RunGateRecord>,
}

fn execution_routine_id(entry: &crate::routines::Execution) -> &str {
    if entry.definition.id.is_empty() {
        &entry.run.routine
    } else {
        &entry.definition.id
    }
}

fn execution_revision(entry: &crate::routines::Execution) -> u64 {
    if entry.definition.revision == 0 && entry.run.revision != 0 {
        entry.run.revision
    } else {
        entry.definition.revision
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct RevisionGateRecord {
    #[serde(
        default,
        skip_serializing_if = "ox_desk_core::routines::RoutineCheckout::is_folder"
    )]
    checkout: ox_desk_core::routines::RoutineCheckout,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gate_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gate_timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gate_authorized_by: Option<String>,
}

impl RevisionGateRecord {
    fn capture(def: &ox_desk_core::routines::RoutineDefinition) -> Self {
        Self {
            checkout: def.checkout,
            gate_command: def.gate_command.clone(),
            gate_timeout_seconds: def.gate_timeout_seconds,
            gate_authorized_by: def.gate_authorized_by.clone(),
        }
    }

    fn has_default_gates(def: &ox_desk_core::routines::RoutineDefinition) -> bool {
        def.checkout.is_folder()
            && def.gate_command.is_none()
            && def.gate_timeout_seconds.is_none()
            && def.gate_authorized_by.is_none()
    }

    fn is_default(&self) -> bool {
        self.checkout.is_folder()
            && self.gate_command.is_none()
            && self.gate_timeout_seconds.is_none()
            && self.gate_authorized_by.is_none()
    }

    fn from_definition(def: &ox_desk_core::routines::RoutineDefinition) -> Option<Self> {
        (!Self::has_default_gates(def)).then(|| Self::capture(def))
    }

    fn apply_to(&self, def: &mut ox_desk_core::routines::RoutineDefinition) {
        def.checkout = self.checkout;
        def.gate_command.clone_from(&self.gate_command);
        def.gate_timeout_seconds = self.gate_timeout_seconds;
        def.gate_authorized_by.clone_from(&self.gate_authorized_by);
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct RunGateRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    definition: Option<RevisionGateRecord>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    skipped_by_gate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gate_exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preflight_phase: Option<crate::routines::PreflightPhase>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preflight_attempt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    completed_folder: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    saved_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gate_output: Option<String>,
}

fn preflight_phase_rank(phase: &Option<crate::routines::PreflightPhase>) -> u8 {
    use crate::routines::PreflightPhase;
    match phase {
        None => 0,
        Some(PreflightPhase::WorktreeProvisioning) => 1,
        Some(PreflightPhase::GateStarted) => 2,
        Some(PreflightPhase::Ready { .. }) => 3,
    }
}

impl RunGateRecord {
    fn has_preflight_or_skip(&self) -> bool {
        self.skipped_by_gate
            || self.preflight_phase.is_some()
            || self.preflight_attempt.is_some()
            || self.completed_folder.is_some()
    }

    fn write_ahead_merge(old: &Self, new: &Self) -> Self {
        let skipped_by_gate = new.skipped_by_gate || old.skipped_by_gate;
        let preflight_phase = if skipped_by_gate {
            None
        } else if preflight_phase_rank(&new.preflight_phase)
            >= preflight_phase_rank(&old.preflight_phase)
        {
            new.preflight_phase.clone()
        } else {
            old.preflight_phase.clone()
        };
        Self {
            definition: old.definition.clone(),
            skipped_by_gate,
            gate_exit_code: new.gate_exit_code.or(old.gate_exit_code),
            preflight_phase,
            preflight_attempt: new
                .preflight_attempt
                .clone()
                .or_else(|| old.preflight_attempt.clone()),
            completed_folder: new
                .completed_folder
                .clone()
                .or_else(|| old.completed_folder.clone()),
            saved_error: new.saved_error.clone().or_else(|| old.saved_error.clone()),
            gate_output: new.gate_output.clone().or_else(|| old.gate_output.clone()),
        }
    }
}

impl RoutineGatesSidecar {
    fn is_empty(&self) -> bool {
        self.definitions.is_empty() && self.runs.is_empty()
    }

    fn resolve_legacy_revision(
        by_rev: &BTreeMap<u64, RevisionGateRecord>,
        revision: u64,
    ) -> Option<&RevisionGateRecord> {
        by_rev.range(..=revision).next_back().map(|(_, rec)| rec)
    }

    fn from_owned(data: &Owned) -> Self {
        use ox_desk_core::routines::RoutineStatus;
        let mut sidecar = Self::default();
        for (routine_id, def) in &data.routines.definitions {
            if routine_id.is_empty() {
                continue;
            }
            let mut by_rev = BTreeMap::new();
            for entry in &data.routines.runs {
                let entry_routine_id = execution_routine_id(entry);
                let entry_rev = execution_revision(entry);
                if entry_routine_id == routine_id {
                    by_rev.insert(entry_rev, RevisionGateRecord::capture(&entry.definition));
                }
            }
            if let Some(revs) = data.routines.revisions.get(routine_id) {
                for rev in revs {
                    by_rev.insert(rev.revision, RevisionGateRecord::capture(rev));
                }
            }
            by_rev.insert(def.revision, RevisionGateRecord::capture(def));
            if by_rev.values().any(|rec| !rec.is_default()) {
                sidecar.definitions.insert(routine_id.clone(), by_rev);
            }
        }
        for entry in &data.routines.runs {
            let definition = RevisionGateRecord::from_definition(&entry.definition);
            let skipped_by_gate = entry.run.status == RoutineStatus::SkippedByGate;
            let has_preflight = entry.preflight_phase.is_some()
                || entry.preflight_attempt.is_some()
                || entry.preflight_completed_folder.is_some();
            if definition.is_some() || skipped_by_gate || has_preflight {
                sidecar.runs.insert(
                    entry.run.id.clone(),
                    RunGateRecord {
                        definition,
                        skipped_by_gate,
                        gate_exit_code: skipped_by_gate
                            .then_some(entry.run.gate_exit_code)
                            .flatten(),
                        preflight_phase: entry.preflight_phase.clone(),
                        preflight_attempt: entry.preflight_attempt.clone(),
                        completed_folder: entry.preflight_completed_folder.clone(),
                        saved_error: if skipped_by_gate
                            || entry.preflight_phase
                                == Some(crate::routines::PreflightPhase::GateStarted)
                        {
                            entry.run.error.clone()
                        } else {
                            None
                        },
                        gate_output: if skipped_by_gate || entry.preflight_phase.is_some() {
                            entry.run.output.clone()
                        } else {
                            None
                        },
                    },
                );
            }
        }
        sidecar
    }

    /// Monotone write-ahead union for run preflight/gate markers ONLY.
    ///
    /// Never writes new or uncommitted `RevisionGateRecord`s to `routine-gates-v1.json`
    /// before `ownership-v1.json` commits; committed revision records are synced strictly
    /// after `ownership-v1.json` commits while preserving existing markers until then.
    fn write_ahead_union(old: &Self, new: &Self) -> Self {
        let definitions = old.definitions.clone();
        let mut runs = old.runs.clone();
        for (run_id, new_rec) in &new.runs {
            if !new_rec.has_preflight_or_skip() {
                continue;
            }
            match runs.get_mut(run_id) {
                Some(existing) => *existing = RunGateRecord::write_ahead_merge(existing, new_rec),
                None => {
                    let mut run_only = new_rec.clone();
                    run_only.definition = None;
                    runs.insert(run_id.clone(), run_only);
                }
            }
        }
        Self { definitions, runs }
    }

    fn restore(self, data: &mut Owned, gate_aware: &RevisionMarkers) {
        use crate::routines::PreflightPhase;
        use ox_desk_core::routines::RoutineStatus;

        for (routine_id, by_rev) in self.definitions {
            if let Some(def) = data.routines.definitions.get_mut(&routine_id)
                && !gate_aware.definition_is_aware(&routine_id, def)
                && RevisionGateRecord::has_default_gates(def)
                && let Some(rec) = Self::resolve_legacy_revision(&by_rev, def.revision)
            {
                rec.apply_to(def);
            }
            if let Some(revs) = data.routines.revisions.get_mut(&routine_id) {
                for (idx, rev) in revs.iter_mut().enumerate() {
                    if !gate_aware.revision_is_aware(&routine_id, idx, rev)
                        && RevisionGateRecord::has_default_gates(rev)
                        && let Some(rec) = Self::resolve_legacy_revision(&by_rev, rev.revision)
                    {
                        rec.apply_to(rev);
                    }
                }
            }
            for (run_idx, entry) in data.routines.runs.iter_mut().enumerate() {
                let entry_routine_id = execution_routine_id(entry);
                let entry_rev = execution_revision(entry);
                if entry_routine_id == routine_id
                    && !gate_aware.run_definition_is_aware(run_idx, &entry.definition)
                    && RevisionGateRecord::has_default_gates(&entry.definition)
                    && let Some(rec) = Self::resolve_legacy_revision(&by_rev, entry_rev)
                {
                    rec.apply_to(&mut entry.definition);
                }
            }
        }

        for (run_id, rec) in self.runs {
            let Some((run_idx, entry)) = data
                .routines
                .runs
                .iter_mut()
                .enumerate()
                .find(|(_, entry)| entry.run.id == run_id)
            else {
                continue;
            };
            if !gate_aware.run_definition_is_aware(run_idx, &entry.definition)
                && RevisionGateRecord::has_default_gates(&entry.definition)
                && let Some(def_rec) = &rec.definition
            {
                def_rec.apply_to(&mut entry.definition);
            }
            if rec.skipped_by_gate {
                if !entry.sent
                    && matches!(
                        entry.run.status,
                        RoutineStatus::Cancelled
                            | RoutineStatus::SkippedByGate
                            | RoutineStatus::Interrupted
                    )
                {
                    entry.run.status = RoutineStatus::SkippedByGate;
                    entry.run.gate_exit_code = rec.gate_exit_code;
                    if entry.run.error.is_none()
                        || entry.run.error.as_deref() == Some(crate::routines::GATE_RESTART_ERROR)
                    {
                        entry.run.error = rec.saved_error;
                    }
                    if entry.run.output.is_none() {
                        entry.run.output = rec.gate_output;
                    }
                }
                continue;
            }
            match rec.preflight_phase {
                Some(PreflightPhase::GateStarted) => {
                    if entry.run.status == RoutineStatus::Queued {
                        continue;
                    }
                    if !entry.sent
                        && matches!(
                            entry.run.status,
                            RoutineStatus::Interrupted | RoutineStatus::Starting
                        )
                    {
                        entry.run.status = RoutineStatus::Starting;
                        entry.run.error = rec.saved_error;
                        entry.preflight_phase = Some(PreflightPhase::GateStarted);
                        entry.preflight_attempt = rec.preflight_attempt;
                    }
                }
                Some(PreflightPhase::WorktreeProvisioning) => {
                    if entry.run.status == RoutineStatus::Queued {
                        continue;
                    }
                    if !entry.sent && !entry.run.status.terminal() {
                        entry.preflight_phase = Some(PreflightPhase::WorktreeProvisioning);
                        entry.preflight_attempt = rec.preflight_attempt;
                    }
                }
                Some(PreflightPhase::Ready { folder }) => {
                    if !entry.sent
                        && !matches!(
                            entry.run.status,
                            RoutineStatus::Completed
                                | RoutineStatus::Failed
                                | RoutineStatus::Cancelled
                                | RoutineStatus::SkippedByGate
                        )
                    {
                        if entry.run.status == RoutineStatus::Interrupted {
                            entry.run.status = RoutineStatus::Starting;
                            entry.run.error = None;
                            entry.run.folder = Some(folder.clone());
                        }
                        if entry.run.output.is_none() {
                            entry.run.output = rec.gate_output;
                        }
                        entry.preflight_completed_folder =
                            rec.completed_folder.or_else(|| Some(folder.clone()));
                        entry.preflight_phase = Some(PreflightPhase::Ready { folder });
                        entry.preflight_attempt = rec.preflight_attempt;
                    } else if entry.sent && !entry.run.status.terminal() {
                        entry.preflight_completed_folder = rec.completed_folder.or(Some(folder));
                    }
                }
                None => {
                    if let Some(folder) = rec.completed_folder {
                        if !entry.sent && !entry.run.status.terminal() {
                            entry.preflight_completed_folder = Some(folder.clone());
                            entry.preflight_phase = Some(PreflightPhase::Ready { folder });
                            entry.preflight_attempt = rec.preflight_attempt;
                        } else if entry.sent && !entry.run.status.terminal() {
                            entry.preflight_completed_folder = Some(folder);
                        }
                    }
                }
            }
        }
    }
}

/// Keep the original ledger readable by a rolled-back host. It ignores the optional
/// extension, and its next write can discard that metadata. Antigravity's session
/// index and its native history live separately and survive such a rollback.
const ANTIGRAVITY: &str = "antigravity";

#[derive(Default, Serialize, Deserialize)]
struct AntigravityRecords {
    /// JSON pointers into the original ledger and the positions of extracted records.
    /// The parent list sorts before paths to lists in its restored records.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    arrays: BTreeMap<String, Vec<(usize, Value)>>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    forwarded: Map<String, Value>,
}

fn references_antigravity(value: &Value) -> bool {
    match value {
        Value::Object(fields) => {
            fields.get("runtime").and_then(Value::as_str) == Some(ANTIGRAVITY)
                || fields.values().any(references_antigravity)
        }
        Value::Array(values) => values.iter().any(references_antigravity),
        _ => false,
    }
}

impl AntigravityRecords {
    fn extract(
        &mut self,
        records: &mut Vec<Value>,
        path: String,
        matches: impl Fn(&Value) -> bool,
    ) {
        let mut index = 0;
        let mut extracted = Vec::new();
        records.retain_mut(|record| {
            let keep = !matches(record);
            if !keep {
                extracted.push((index, record.take()));
            }
            index += 1;
            keep
        });
        if !extracted.is_empty() {
            self.arrays.insert(path, extracted);
        }
    }

    fn restore(self, data: &mut Value) -> io::Result<()> {
        for (path, records) in self.arrays {
            let list = data
                .pointer_mut(&path)
                .and_then(Value::as_array_mut)
                .ok_or_else(|| io::Error::other("Invalid Antigravity ledger collection"))?;
            for (index, record) in records {
                if index > list.len() {
                    return Err(io::Error::other(
                        "Invalid Antigravity ledger record position",
                    ));
                }
                list.insert(index, record);
            }
        }
        if !self.forwarded.is_empty() {
            let forwarded = data["forwarded"]
                .as_object_mut()
                .ok_or_else(|| io::Error::other("Invalid Antigravity ledger forwarded jobs"))?;
            forwarded.extend(self.forwarded);
        }
        Ok(())
    }
}

fn encode_owned(data: &Owned) -> io::Result<Vec<u8>> {
    let mut json = serde_json::to_value(data)?;
    let mut extra = AntigravityRecords::default();
    let scopes = json["scopes"].as_array_mut().expect("serialized scopes");
    for (index, scope) in scopes.iter_mut().enumerate() {
        if !references_antigravity(&scope["scope"]) {
            extra.extract(
                scope["sessions"]
                    .as_array_mut()
                    .expect("serialized sessions"),
                format!("/scopes/{index}/sessions"),
                references_antigravity,
            );
        }
    }
    extra.extract(scopes, "/scopes".into(), |scope| {
        references_antigravity(&scope["scope"])
    });
    for path in [
        "/grants",
        "/shell_grants",
        "/asking",
        "/outcomes",
        "/handoffs",
        "/windows",
        "/worker_notices/pending",
        "/worker_notices/latest",
    ] {
        if let Some(records) = json.pointer_mut(path).and_then(Value::as_array_mut) {
            extra.extract(records, path.into(), references_antigravity);
        }
    }
    if let Some(jobs) = json.get_mut("forwarded").and_then(Value::as_object_mut) {
        jobs.retain(|id, job| {
            if references_antigravity(job) {
                extra.forwarded.insert(id.clone(), job.take());
                false
            } else {
                true
            }
        });
    }
    if let Some(defs) = json
        .pointer_mut("/routines/definitions")
        .and_then(Value::as_object_mut)
    {
        for (id, def) in &data.routines.definitions {
            if let Some(def_obj) = defs.get_mut(id).and_then(Value::as_object_mut) {
                def_obj.insert(STEPS_AWARE_REVISION_FIELD.into(), Value::from(def.revision));
                def_obj.insert(GATE_AWARE_REVISION_FIELD.into(), Value::from(def.revision));
            }
        }
    }
    if let Some(revs_map) = json
        .pointer_mut("/routines/revisions")
        .and_then(Value::as_object_mut)
    {
        for (id, revs) in &data.routines.revisions {
            if let Some(arr) = revs_map.get_mut(id).and_then(Value::as_array_mut) {
                for (rev, raw_rev) in revs.iter().zip(arr.iter_mut()) {
                    if let Some(rev_obj) = raw_rev.as_object_mut() {
                        rev_obj
                            .insert(STEPS_AWARE_REVISION_FIELD.into(), Value::from(rev.revision));
                        rev_obj.insert(GATE_AWARE_REVISION_FIELD.into(), Value::from(rev.revision));
                    }
                }
            }
        }
    }
    if let Some(runs) = json
        .pointer_mut("/routines/runs")
        .and_then(Value::as_array_mut)
    {
        for (entry, raw) in data.routines.runs.iter().zip(runs.iter_mut()) {
            if let Some(def_obj) = raw.get_mut("definition").and_then(Value::as_object_mut) {
                def_obj.insert(
                    STEPS_AWARE_REVISION_FIELD.into(),
                    Value::from(entry.definition.revision),
                );
                def_obj.insert(
                    GATE_AWARE_REVISION_FIELD.into(),
                    Value::from(entry.definition.revision),
                );
            }
            if let Some(run_obj) = raw.get_mut("run").and_then(Value::as_object_mut) {
                run_obj.remove("gate_exit_code");
                if entry.run.status == ox_desk_core::routines::RoutineStatus::SkippedByGate {
                    run_obj.insert("status".into(), Value::String("cancelled".into()));
                } else if entry.preflight_phase
                    == Some(crate::routines::PreflightPhase::GateStarted)
                {
                    run_obj.insert("status".into(), Value::String("interrupted".into()));
                    run_obj.insert(
                        "error".into(),
                        Value::String(crate::routines::GATE_RESTART_ERROR.into()),
                    );
                }
            }
        }
    }
    if !extra.arrays.is_empty() || !extra.forwarded.is_empty() {
        json[ANTIGRAVITY] = serde_json::to_value(extra)?;
    }
    Ok(serde_json::to_vec(&json)?)
}

fn decode_owned(reader: impl io::Read) -> io::Result<(Owned, RevisionMarkers, RevisionMarkers)> {
    let mut json: Value = serde_json::from_reader(reader)?;
    if let Some(extra) = json
        .as_object_mut()
        .and_then(|data| data.remove(ANTIGRAVITY))
    {
        serde_json::from_value::<AntigravityRecords>(extra)?.restore(&mut json)?;
    }
    let gate_aware = RevisionMarkers::capture(&json, GATE_AWARE_REVISION_FIELD);
    let steps = RevisionMarkers::capture(&json, STEPS_AWARE_REVISION_FIELD);
    Ok((serde_json::from_value(json)?, gate_aware, steps))
}

// Keep payloads outside ownership-v1 so a rolled-back host rewriting that
// file cannot erase them. Only queue mutations rewrite the attachment bytes.
pub(crate) const QUEUES: &str = "prompt-queues-v1.json";
type Prompts = Vec<ox_desk_core::mentions::QueuedPrompt>;

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct SavedQueue {
    scope: Scope,
    thread: String,
    pub(crate) prompts: Prompts,
    // Written before dispatch. After an interrupted send, require an explicit
    // decision instead of replaying a possibly accepted input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sending: Option<String>,
}

pub(crate) struct Ledger {
    queues: Vec<SavedQueue>,
    failed: bool,
    path: PathBuf,
    sidecar: RoutineGatesSidecar,
    pub(crate) data: Owned,
    #[cfg(test)]
    pub(crate) simulated_crash_after_writes: Option<usize>,
}
impl Ledger {
    pub(crate) fn open(dir: &Path) -> io::Result<Self> {
        let path = dir.join(LEDGER);
        let (mut data, gate_aware, steps) = match File::open(&path) {
            Ok(f) => decode_owned(BufReader::new(f))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => (
                Owned::default(),
                RevisionMarkers::default(),
                RevisionMarkers::default(),
            ),
            Err(e) => return Err(e),
        };
        let sidecar = match File::open(dir.join(ROUTINE_GATES_SIDECAR)) {
            Ok(f) => {
                let sidecar: RoutineGatesSidecar = serde_json::from_reader(BufReader::new(f))?;
                sidecar.clone().restore(&mut data, &gate_aware);
                sidecar
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => RoutineGatesSidecar::default(),
            Err(e) => return Err(e),
        };
        restore_steps(dir, &mut data, &steps)?;
        let queues = match File::open(dir.join(QUEUES)) {
            Ok(file) => serde_json::from_reader(BufReader::new(file))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        Ok(Self {
            queues,
            path,
            sidecar,
            data,
            failed: false,
            #[cfg(test)]
            simulated_crash_after_writes: None,
        })
    }
    pub(crate) fn queue(&self, scope: &Scope, thread: &str) -> Option<&SavedQueue> {
        self.queues
            .iter()
            .find(|q| &q.scope == scope && q.thread == thread)
    }

    pub(crate) fn restore_queues(&self, scope: &Scope) -> (BTreeMap<String, Prompts>, bool) {
        let mut uncertain = false;
        let queues = self
            .queues
            .iter()
            .filter(|q| &q.scope == scope)
            .map(|q| {
                uncertain |= q.sending.is_some();
                (q.thread.clone(), q.prompts.clone())
            })
            .collect();
        (queues, uncertain)
    }

    pub(crate) fn save_queue(
        &mut self,
        scope: &Scope,
        thread: &str,
        prompts: &[ox_desk_core::mentions::QueuedPrompt],
        sending: Option<String>,
    ) -> io::Result<()> {
        let mut queues = self.queues.clone();
        queues.retain(|q| &q.scope != scope || q.thread != thread);
        if !prompts.is_empty() {
            queues.push(SavedQueue {
                scope: scope.clone(),
                thread: thread.into(),
                prompts: prompts.to_vec(),
                sending,
            });
        }
        self.write_queues(queues)
    }

    pub(crate) fn merged_queues(&self, other: &Self) -> io::Result<Vec<SavedQueue>> {
        let mut merged = self.queues.clone();
        for queue in &other.queues {
            match self.queue(&queue.scope, &queue.thread) {
                None => merged.push(queue.clone()),
                Some(ours) if ours == queue => (),
                Some(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "Both releases hold different follow-ups for the same session.",
                    ));
                }
            }
        }
        Ok(merged)
    }

    pub(crate) fn write_queues(&mut self, queues: Vec<SavedQueue>) -> io::Result<()> {
        if self.queues != queues {
            let path = self.path.with_file_name(QUEUES);
            write_private(&path, &serde_json::to_vec(&queues)?)
                .inspect_err(|_| self.failed = true)?;
            self.queues = queues;
        }
        Ok(())
    }

    pub(crate) fn failed(&self) -> bool {
        self.failed
    }
    pub(crate) fn begin(&mut self, seq: u64) -> io::Result<()> {
        for scope in &mut self.data.scopes {
            scope.pending.clear();
        }
        if self.data.reserved <= seq {
            self.reserve(seq)
        } else if RoutineGatesSidecar::from_owned(&self.data) != self.sidecar {
            if let Err(e) = self.save() {
                self.failed = true;
                return Err(e);
            }
            Ok(())
        } else {
            Ok(())
        }
    }
    pub(crate) fn next_sequence(&mut self, current: u64) -> io::Result<u64> {
        let next = current
            .checked_add(1)
            .ok_or_else(|| io::Error::other("Host sequence exhausted"))?;
        self.reserve(next)?;
        Ok(next)
    }
    fn reserve(&mut self, seq: u64) -> io::Result<()> {
        if self.data.reserved <= seq {
            let old = self.data.reserved;
            self.data.reserved = seq
                .checked_add(4096)
                .ok_or_else(|| io::Error::other("Sequence exhausted"))?;
            if let Err(e) = self.save() {
                self.data.reserved = old;
                self.failed = true;
                return Err(e);
            }
        }
        Ok(())
    }
    /// Change the host-level records atomically, restoring them if the write fails.
    pub(crate) fn change(&mut self, f: impl FnOnce(&mut Owned)) -> io::Result<()> {
        let before = self.data.clone();
        f(&mut self.data);
        if self.data == before {
            return Ok(());
        }
        let trim = |n: usize| n.saturating_sub(KEPT);
        let drop = trim(self.data.outcomes.len());
        self.data.outcomes.drain(..drop);
        let failed = self
            .data
            .handoffs
            .iter()
            .filter(|h| h.status != "starting")
            .count();
        let mut excess = trim(failed);
        self.data.handoffs.retain(|h| {
            if excess > 0 && h.status != "starting" {
                excess -= 1;
                false
            } else {
                true
            }
        });
        if let Err(e) = self.save() {
            self.data = before;
            self.failed = true;
            return Err(e);
        }
        Ok(())
    }
    /// A new epoch never replays a launch: pending YOLO requests become declined
    /// and handoffs that had not started their first turn become failed.
    /// `cause` completes "The OX session host …", e.g. "restarted for an update".
    pub(crate) fn retire(&mut self, cause: &str) -> io::Result<()> {
        self.change(|data| {
            for origin in std::mem::take(&mut data.asking) {
                data.record_outcome(Outcome {
                    origin,
                    status: "declined".into(),
                    message: format!("The OX session host {cause} before the operator answered, so the YOLO request was declined. Start the worker again if it is still needed."),
                });
            }
            for h in &mut data.handoffs {
                if h.status == "starting" {
                    h.status = "failed".into();
                    h.message = Some(format!(
                        "The OX session host {cause} before the new session's first turn. Nothing was retried. Start the handoff again."
                    ));
                }
            }
        })
    }
    pub(crate) fn update(&mut self, state: SavedScope) -> io::Result<()> {
        let index = self.data.scopes.iter().position(|e| e.scope == state.scope);
        let previous = match index {
            Some(i) if self.data.scopes[i] == state => return Ok(()),
            Some(i) => Some(std::mem::replace(&mut self.data.scopes[i], state)),
            None => {
                self.data.scopes.push(state);
                None
            }
        };
        if let Err(e) = self.save() {
            if let (Some(i), Some(prior)) = (index, previous) {
                self.data.scopes[i] = prior;
            } else {
                self.data.scopes.pop();
            }
            self.failed = true;
            return Err(e);
        }
        Ok(())
    }
    fn save(&mut self) -> io::Result<()> {
        let state_dir = self.path.parent().expect("state directory");
        let sidecar_path = state_dir.join(ROUTINE_GATES_SIDECAR);
        let target_sidecar = RoutineGatesSidecar::from_owned(&self.data);
        let union_sidecar = RoutineGatesSidecar::write_ahead_union(&self.sidecar, &target_sidecar);
        let write_ahead_bytes = if union_sidecar != self.sidecar {
            Some(serde_json::to_vec(&union_sidecar)?)
        } else {
            None
        };
        let ledger_bytes = encode_owned(&self.data)?;
        let compact_bytes = if target_sidecar != union_sidecar && !target_sidecar.is_empty() {
            Some(serde_json::to_vec(&target_sidecar)?)
        } else {
            None
        };

        #[cfg(test)]
        let mut writes_completed = 0usize;
        #[cfg(test)]
        let crash_limit = self.simulated_crash_after_writes;

        // 1. Write-ahead union: persist any added/upgraded run preflight or skip markers
        // BEFORE `ownership-v1.json`, while preserving existing markers until commit.
        // Uncommitted `RevisionGateRecord`s are NEVER written ahead of `ownership-v1.json`.
        if let Some(bytes) = write_ahead_bytes {
            write_atomic(&sidecar_path, &bytes)?;
            sync_dir(state_dir)?;
            self.sidecar = union_sidecar.clone();
            #[cfg(test)]
            {
                writes_completed += 1;
                if crash_limit == Some(writes_completed) {
                    return Err(io::Error::other(
                        "simulated crash after sidecar write-ahead",
                    ));
                }
            }
        }

        // 2. Commit `ownership-v1.json` (with inline `gate_aware_revision` markers).
        write_atomic(&self.path, &ledger_bytes)?;
        sync_dir(state_dir)?;
        save_steps(state_dir, &self.data)?;
        #[cfg(test)]
        {
            writes_completed += 1;
            if crash_limit == Some(writes_completed) {
                return Err(io::Error::other(
                    "simulated crash after ownership ledger commit",
                ));
            }
        }

        // 3. Post-commit sidecar sync: write committed `RevisionGateRecord`s and prune
        // cleared run markers ONLY after `ownership-v1.json` has atomically committed.
        if target_sidecar != self.sidecar {
            if target_sidecar.is_empty() {
                match fs::remove_file(&sidecar_path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            } else if let Some(bytes) = compact_bytes {
                write_atomic(&sidecar_path, &bytes)?;
            }
            sync_dir(state_dir)?;
            self.sidecar = target_sidecar;
        }
        Ok(())
    }
}

pub(crate) fn sync_dir(state_dir: &Path) -> io::Result<()> {
    // fsync is defined for directory descriptors on supported local filesystems.
    // Rust may use Darwin F_FULLFSYNC for File::sync_all, intended for regular files.
    let dir = File::open(state_dir)?;
    if unsafe { libc::fsync(std::os::fd::AsRawFd::as_raw_fd(&dir)) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(tmp, path)?;
    Ok(())
}

fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic(path, bytes)?;
    sync_dir(path.parent().expect("state directory"))
}

pub(crate) const STEPS: &str = "routine-steps-v1.json";
fn step_context(d: &ox_desk_core::routines::RoutineDefinition) -> Value {
    serde_json::json!({"folder":d.folder,"checkout":d.checkout,"schedule":d.schedule,"event":d.event,"enabled":d.enabled,"archived":d.archived,"gate_timeout_seconds":d.gate_timeout_seconds})
}
fn save_steps(dir: &Path, data: &Owned) -> io::Result<()> {
    let mut saves = std::collections::BTreeMap::new();
    // Retain empty revisions as clear markers while older step revisions exist.
    let pipelines: std::collections::HashSet<_> = data
        .routines
        .definitions
        .values()
        .chain(data.routines.revisions.values().flatten())
        .filter(|d| !d.steps.is_empty())
        .map(|d| &d.id)
        .collect();
    for def in data
        .routines
        .definitions
        .values()
        .chain(data.routines.revisions.values().flatten())
        .filter(|d| pipelines.contains(&d.id))
    {
        saves.insert(
            format!("def:{}:{}", def.id, def.revision),
            serde_json::json!({"steps":def.steps,"context":step_context(def)}),
        );
    }
    for e in data
        .routines
        .runs
        .iter()
        .filter(|e| !e.definition.steps.is_empty())
    {
        saves.insert(
            format!("run:{}", e.run.id),
            serde_json::json!({
            "steps":e.definition.steps, "results":e.run.step_results,
            "context":step_context(&e.definition), "job":e.step_job,
            "sensitivity":e.step_sensitivity,
            }),
        );
    }
    let path = dir.join(STEPS);
    let old = crate::engine::review_guide::read_records(&path)?;
    let known = |k: &str| k.starts_with("def:") || k.starts_with("run:");
    if saves
        .iter()
        .all(|(k, v)| old.get(k).is_some_and(|r| r["value"] == *v))
        && old.keys().all(|k| !known(k) || saves.contains_key(k))
    {
        return Ok(());
    }
    crate::engine::review_guide::update(&path, |entries| {
        entries.retain(|k, _| !known(k) || saves.contains_key(k));
        for (key, v) in saves {
            let row = entries.entry(key).or_insert_with(|| serde_json::json!({}));
            if row["value"] != v {
                row["updated"] = crate::engine::fleet::now().into();
                row["value"] = v;
            }
        }
    })
}
fn restore_steps(dir: &Path, data: &mut Owned, aware: &RevisionMarkers) -> io::Result<()> {
    let rows = crate::engine::review_guide::read_records(&dir.join(STEPS))?;
    let mut defs: BTreeMap<&str, BTreeMap<u64, &Value>> = BTreeMap::new();
    for (key, row) in &rows {
        if let Some((id, rev)) = key.strip_prefix("def:").and_then(|k| k.rsplit_once(':'))
            && let Ok(rev) = rev.parse()
        {
            defs.entry(id).or_default().insert(rev, &row["value"]);
        }
    }
    let restore = |def: &mut ox_desk_core::routines::RoutineDefinition,
                   run: Option<&Value>|
     -> io::Result<()> {
        let prior = defs
            .get(def.id.as_str())
            .and_then(|map| map.range(..=def.revision).next_back());
        if let Some(row) = run.or_else(|| prior.map(|(_, v)| *v)) {
            if def.steps.is_empty() {
                def.steps = serde_json::from_value(row["steps"].clone())?;
            }
            // Only the gate ledger may restore authority. An older editor could
            // change a trigger or directory without seeing executable steps.
            if def.has_step_gate() && row["context"] != step_context(def) {
                def.gate_authorized_by = None;
            }
        }
        Ok(())
    };
    for (id, d) in &mut data.routines.definitions {
        if !aware.definition_is_aware(id, d) {
            restore(d, None)?;
        }
    }
    for (id, revs) in &mut data.routines.revisions {
        for (idx, d) in revs.iter_mut().enumerate() {
            if !aware.revision_is_aware(id, idx, d) {
                restore(d, None)?;
            }
        }
    }
    for (idx, e) in data.routines.runs.iter_mut().enumerate() {
        if aware.run_definition_is_aware(idx, &e.definition) {
            continue;
        }
        let row = rows.get(&format!("run:{}", e.run.id)).map(|r| &r["value"]);
        restore(&mut e.definition, row)?;
        if let Some(row) = row {
            e.run.step_results = serde_json::from_value(row["results"].clone())?;
            e.step_job = serde_json::from_value(row["job"].clone())?;
            if let Some(levels) = row.get("sensitivity") {
                e.step_sensitivity = serde_json::from_value(levels.clone())?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn handoffs_match_the_destination_and_bound_an_unknown_model_conservatively() {
        use ox_desk_core::runtime::Runtime;
        let sub = Runtime::Claude.route(None);
        let api = Runtime::Codex.route(Some("fixture".into()));
        let mut windows = Vec::new();
        // Nothing seen and no catalog entry: the selection's 64k default applies.
        assert_eq!(handoff_window(&windows, &sub, None), None);
        assert_eq!(
            ox_desk_core::handoff::Budget::new(handoff_window(&windows, &sub, None), "").window,
            ox_desk_core::handoff::DEFAULT_CONTEXT
        );
        // The catalog alone is used for an API alias.
        assert_eq!(handoff_window(&windows, &api, Some(128_000)), Some(128_000));
        record_window(
            &mut windows,
            Window {
                route: sub.clone(),
                model: Some("opus".into()),
                tokens: 200_000,
            },
        );
        assert_eq!(handoff_window(&windows, &sub, None), Some(200_000));
        assert_eq!(
            handoff_window(&windows, &api, None),
            None,
            "windows are per route"
        );
        // A subscription uses the tightest observed window across its reported models,
        // without artificially clamping to the 64k fallback.
        record_window(
            &mut windows,
            Window {
                route: sub.clone(),
                model: Some("sonnet".into()),
                tokens: 1_000_000,
            },
        );
        record_window(
            &mut windows,
            Window {
                route: sub.clone(),
                model: Some("opus".into()),
                tokens: 180_000,
            },
        );
        assert_eq!(windows.len(), 2);
        assert_eq!(handoff_window(&windows, &sub, None), Some(180_000));
        // A single 1M subscription route preserves its full 1M observed context window,
        // while bogus huge reports stay bounded by MAX_HANDOFF_CONTEXT.
        let big_sub = Runtime::Antigravity.route(None);
        record_window(
            &mut windows,
            Window {
                route: big_sub.clone(),
                model: Some("gemini-4-neon".into()),
                tokens: 1_000_000,
            },
        );
        assert_eq!(handoff_window(&windows, &big_sub, None), Some(1_000_000));
        record_window(
            &mut windows,
            Window {
                route: big_sub.clone(),
                model: Some("gemini-4-neon".into()),
                tokens: 10_000_000,
            },
        );
        assert_eq!(
            handoff_window(&windows, &big_sub, None),
            Some(MAX_HANDOFF_CONTEXT)
        );
        // Reported and catalog windows together: the tighter one.
        record_window(
            &mut windows,
            Window {
                route: api.clone(),
                model: Some("fixture".into()),
                tokens: 272_000,
            },
        );
        assert_eq!(handoff_window(&windows, &api, Some(128_000)), Some(128_000));
        // A secondary model reported on this same route never overrides the destination.
        record_window(
            &mut windows,
            Window {
                route: api.clone(),
                model: Some("helper".into()),
                tokens: 1_000_000,
            },
        );
        assert_eq!(handoff_window(&windows, &api, None), Some(272_000));
        record_window(
            &mut windows,
            Window {
                route: api.clone(),
                model: Some("helper".into()),
                tokens: 8_000,
            },
        );
        assert_eq!(handoff_window(&windows, &api, Some(128_000)), Some(128_000));
        record_window(
            &mut windows,
            Window {
                route: sub.clone(),
                model: None,
                tokens: 32_000,
            },
        );
        assert_eq!(handoff_window(&windows, &sub, None), Some(32_000));
        for n in 0..100 {
            record_window(
                &mut windows,
                Window {
                    route: sub.clone(),
                    model: Some(format!("m{n}")),
                    tokens: 1,
                },
            );
        }
        assert_eq!(windows.len(), WINDOWS);
    }

    use super::*;
    use ox_desk_core::{
        host_protocol::{AskView, SessionOutcome, Timeline, TimelineItem},
        modes::Level,
        origin::{Origin, ParentRef, Relation, WorkerMode},
        runtime::{RequestId, Route, Runtime},
    };
    #[test]
    fn an_old_host_can_read_and_write_the_ledger_after_antigravity_use() {
        let tmp = tempfile::tempdir().unwrap();
        let mut db = Ledger::open(tmp.path()).unwrap();
        let scope = |runtime: Runtime| Scope {
            project: "/project".into(),
            route: runtime.route(None),
        };
        let agy = scope(Runtime::Antigravity);
        let codex = scope(Runtime::Codex);
        let claude = scope(Runtime::Claude);
        let origin = Origin {
            linked: None,
            relation: Relation::Handoff,
            parent: ParentRef {
                project: agy.project.clone(),
                scope: Some(agy.clone()),
                session: Some("antigravity:native".into()),
                runtime: Some(Runtime::Antigravity),
            },
            launch: "operator".into(),
            by_operator: true,
            runtime: Runtime::Codex,
            route: codex.route.clone(),
            mode: WorkerMode::Session,
            job_id: 0,
            requested: Level::Read,
            ceiling: Level::Read,
            source: None,
            started: None,
            decided: None,
            yolo: None,
            handoff: None,
            requested_model: None,
            pinned_model: None,
        };
        let session = |id: &str, origin| SavedSession {
            id: id.into(),
            title: id.into(),
            parent: None,
            updated_at: 42,
            active: false,
            worker: false,
            origin,
            marks: None,
            access: None,
            requested_resume_access: None,
            last_result: Some(SessionResult {
                turn: format!("{id}-turn"),
                completed_at: 41,
                outcome: SessionOutcome::Completed,
            }),
            memory_attachment: None,
            memory_activity: vec![],
        };
        let saved = |scope: &Scope, sessions| SavedScope {
            scope: scope.clone(),
            sessions,
            pending: vec![],
        };
        let mut codex_row = session("existing-codex", None);
        codex_row.worker = true;
        let mut continued = session("continued", Some(origin.clone()));
        // Older ledgers considered all stamped sessions workers, including handoffs.
        continued.worker = true;
        let recovered = saved(&codex, vec![continued.clone(), codex_row.clone()]).recover();
        assert_eq!(recovered.sessions[0].detail["worker"], false);
        assert_eq!(
            recovered.sessions[0].detail["origin"]["relation"],
            "handoff"
        );
        assert_eq!(recovered.sessions[1].detail["worker"], true);
        let claude_row = session("existing-claude", None);
        for state in [
            saved(&agy, vec![session("antigravity:native", None)]),
            saved(&codex, vec![continued, codex_row.clone()]),
            saved(&claude, vec![claude_row.clone()]),
        ] {
            db.update(state).unwrap();
        }
        db.change(|data| {
            data.handoffs.push(HandoffRecord {
                id: "from-antigravity".into(),
                target: codex.clone(),
                origin,
                status: "failed".into(),
                message: None,
            });
            for scope in [&codex, &agy, &claude] {
                data.windows.push(Window {
                    route: scope.route.clone(),
                    model: None,
                    tokens: 64_000,
                });
            }
        })
        .unwrap();
        db.reserve(80).unwrap();
        let initial = db.data.clone();
        let path = tmp.path().join(LEDGER);
        let raw = fs::read(&path).unwrap();
        let mut legacy_json: Value = serde_json::from_slice(&raw).unwrap();
        assert!(
            legacy_json
                .as_object_mut()
                .unwrap()
                .remove(ANTIGRAVITY)
                .is_some()
        );
        assert!(!references_antigravity(&legacy_json));
        // The old ledger deserializes exactly these fields and ignores the extension.
        let mut legacy: Owned = serde_json::from_slice(&raw).unwrap();
        assert_eq!(legacy.reserved, initial.reserved);
        assert_eq!(legacy.scopes.len(), 2);
        assert!(legacy.scopes[0] == saved(&codex, vec![codex_row]));
        assert!(legacy.scopes[1] == saved(&claude, vec![claude_row]));
        assert_eq!(
            legacy.windows,
            [initial.windows[0].clone(), initial.windows[2].clone()]
        );
        assert!(legacy.handoffs.is_empty());
        assert!(Ledger::open(tmp.path()).unwrap().data == initial);

        // A write from the rolled-back binary can drop the optional metadata.
        // The next upgrade still sees the updated legacy watermark and rows.
        legacy.reserved += 4096;
        fs::write(path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(Ledger::open(tmp.path()).unwrap().data == legacy);
    }
    #[test]
    fn a_publication_at_the_exact_block_boundary_survives_host_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let mut db = Ledger::open(tmp.path()).unwrap();
        db.begin(0).unwrap();
        let last = db.next_sequence(db.data.reserved - 1).unwrap();
        let mut restarted = Ledger::open(tmp.path()).unwrap();
        let initial = restarted.data.reserved;
        assert!(initial > last);
        restarted.begin(initial).unwrap();
        assert!(restarted.next_sequence(initial).unwrap() > initial);
        assert!(restarted.next_sequence(u64::MAX).is_err());
    }
    #[test]
    fn a_failed_reservation_never_advances_the_published_watermark() {
        let tmp = tempfile::tempdir().unwrap();
        let mut db = Ledger::open(tmp.path()).unwrap();
        db.begin(0).unwrap();
        let previous = db.data.reserved;
        fs::create_dir(db.path.with_extension("tmp")).unwrap();
        assert!(db.reserve(previous).is_err());
        assert!(db.failed());
        assert_eq!(db.data.reserved, previous);
        assert_eq!(Ledger::open(tmp.path()).unwrap().data.reserved, previous);
    }
    #[test]
    fn restart_retires_effects_and_preserves_only_metadata_and_a_monotonic_cursor() {
        let tmp = tempfile::tempdir().unwrap();
        let scope = Scope {
            project: "/test".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let result = SessionResult {
            turn: "previous-turn".into(),
            completed_at: 2,
            outcome: SessionOutcome::Completed,
        };
        let old: SavedSession = serde_json::from_value(serde_json::json!({
            "id": "old", "title": "Before result metadata", "parent": null,
            "updated_at": 1, "active": false,
        }))
        .unwrap();
        assert!(old.last_result.is_none());
        let row = SessionView {
            id: "worker".into(),
            title: "inspect tests".into(),
            parent: Some("parent".into()),
            status: "running".into(),
            updated_at: 3,
            capabilities: vec!["stop".into()],
            detail: serde_json::json!({"owned":true,"authorization":"live-token","last_result":result}),
        };
        let ask = AskView {
            changes: Vec::new(),
            command: None,
            id: RequestId::Number(22),
            turn: None,
            item: None,
            choice_details: vec![],
            token: "ask-token".into(),
            thread: Some("worker".into()),
            title: "Review command".into(),
            detail: "sensitive command".into(),
            choices: vec![],
            questions: vec![],
            held_for_parent: false,
            lock_screen: None,
            secret: None,
        };
        let timeline = Timeline {
            items: vec![TimelineItem {
                id: "item".into(),
                turn: "turn".into(),
                role: "user".into(),
                text: "private transcript".into(),
                revision: 1,
                detail: serde_json::Value::Null,
            }],
            detail: serde_json::Value::Null,
            ..Default::default()
        };
        let view = ScopeState {
            scope,
            connection: "ready".into(),
            sessions: vec![row],
            asks: vec![ask],
            transcripts: [("worker".into(), timeline)].into(),
            capabilities: vec![],
            detail: serde_json::Value::Null,
            synced: Default::default(),
        };
        let mut db = Ledger::open(tmp.path()).unwrap();
        db.reserve(42).unwrap();
        db.update(SavedScope::from_state(&view)).unwrap();
        drop(db);
        let raw = fs::read_to_string(tmp.path().join("ownership-v1.json")).unwrap();
        for private in ["private transcript", "sensitive command", "live-token"] {
            assert!(!raw.contains(private));
        }
        let db = Ledger::open(tmp.path()).unwrap();
        assert!(db.data.reserved > 42);
        let restored = db.data.scopes[0].recover();
        assert_eq!(restored.sessions[0].status, "interrupted");
        assert_eq!(restored.sessions[0].last_result(), Some(result));
        assert_eq!(restored.sessions[0].parent.as_deref(), Some("parent"));
        // A recovered row has no process: it shows Ended and a send reopens it, and a Codex
        // thread keeps accepting image attachments for that send.
        assert_eq!(
            restored.sessions[0].capabilities,
            ["open", "send", "ended", "attach_file", "attach_image"]
        );
        assert!(restored.asks.is_empty());
        assert!(restored.transcripts.is_empty());
        assert_eq!(restored.detail["retired_approvals"], 1);
    }

    #[test]
    fn routine_gates_ledger_rolls_back_to_ff7978a4_schema_and_survives_legacy_rewrite() {
        use crate::routines::{GATE_RESTART_ERROR, PreflightPhase};
        use ox_desk_core::routines::{
            RoutineCheckout, RoutineDefinition, RoutineEvent, RoutineRoute, RoutineStatus,
        };
        use std::path::PathBuf;

        // Exact RoutineStatus enum from `ff7978a4:app/ox-desk-core/src/routines.rs`
        // (no `SkippedByGate` variant!).
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum LegacyFf7978a4Status {
            Queued,
            Starting,
            Running,
            Waiting,
            Completed,
            Failed,
            Cancelled,
            Interrupted,
        }

        // Exact RoutineDefinition from `ff7978a4` (no `checkout`, `gate_command`, `gate_authorized_by`).
        #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        struct LegacyFf7978a4Definition {
            #[serde(default)]
            id: String,
            #[serde(default)]
            revision: u64,
            title: String,
            instructions: String,
            #[serde(default)]
            enabled: bool,
            #[serde(default)]
            archived: bool,
            #[serde(default)]
            owner: String,
            project: Option<String>,
            folder: Option<PathBuf>,
            schedule: Option<ox_desk_core::routines::RoutineSchedule>,
            event: Option<ox_desk_core::routines::RoutineSubscription>,
            primary: RoutineRoute,
            backup: Option<RoutineRoute>,
            #[serde(default)]
            continuing: bool,
            #[serde(default)]
            updated_at: i64,
            #[serde(default)]
            updated_by: String,
        }

        // Exact RoutineRun from `ff7978a4` (no `gate_exit_code`).
        #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        struct LegacyFf7978a4Run {
            id: String,
            routine: String,
            revision: u64,
            occurrence: String,
            scheduled_at: i64,
            event: Option<RoutineEvent>,
            status: LegacyFf7978a4Status,
            thread: Option<String>,
            folder: Option<PathBuf>,
            attempts: Vec<ox_desk_core::routines::RoutineAttempt>,
            error: Option<String>,
            #[serde(default)]
            output: Option<String>,
            #[serde(default)]
            previous_thread: Option<String>,
            #[serde(default)]
            can_recover: bool,
            #[serde(default)]
            recovered_from: Option<String>,
        }

        #[derive(Clone, PartialEq, Serialize, Deserialize)]
        struct LegacyFf7978a4Execution {
            run: LegacyFf7978a4Run,
            definition: LegacyFf7978a4Definition,
            baseline_turn: Option<String>,
            sent: bool,
            cancelling: bool,
            #[serde(default)]
            checkpoint: Option<String>,
            #[serde(default)]
            recovery_checkpoint: Option<crate::routines::Checkpoint>,
            #[serde(default)]
            last_action: Option<String>,
        }

        #[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
        struct LegacyFf7978a4Routines {
            definitions: BTreeMap<String, LegacyFf7978a4Definition>,
            runs: Vec<LegacyFf7978a4Execution>,
            #[serde(default)]
            revisions: BTreeMap<String, Vec<LegacyFf7978a4Definition>>,
            calendar_cursor: BTreeMap<String, i64>,
            leads: BTreeMap<String, crate::routines::Lead>,
        }

        #[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
        struct LegacyFf7978a4Owned {
            #[serde(default)]
            routines: LegacyFf7978a4Routines,
            #[serde(default)]
            scopes: Vec<SavedScope>,
            reserved: u64,
        }

        let tmp = tempfile::tempdir().unwrap();
        let ready_wt = tmp.path().join("wt-ready");
        fs::create_dir(&ready_wt).unwrap();
        let mut db = Ledger::open(tmp.path()).unwrap();
        let mut routine_id = String::new();
        let mut skipped_run_id = String::new();
        let mut gate_started_run_id = String::new();
        let mut ready_run_id = String::new();

        db.change(|data| {
            let def = RoutineDefinition {
                steps: vec![],
                id: String::new(),
                revision: 0,
                title: "Hourly triage".into(),
                instructions: "Triage new logs.".into(),
                enabled: true,
                archived: false,
                owner: String::new(),
                project: None,
                folder: Some(tmp.path().to_path_buf()),
                checkout: RoutineCheckout::Worktree,
                gate_command: Some("test -s inbox.log".into()),
                gate_timeout_seconds: Some(180),
                gate_authorized_by: Some("local-operator".into()),
                schedule: None,
                event: None,
                primary: RoutineRoute {
                    route: Route::CODEX_SUBSCRIPTION,
                    access: ox_desk_core::runtime::Access::ReadOnly,
                    model: None,
                },
                backup: None,
                continuing: false,
                updated_at: 0,
                updated_by: String::new(),
            };
            routine_id = data
                .routines
                .save(def, "host-1", "local-operator", 100)
                .unwrap();
            let saved_def = data.routines.definitions[&routine_id].clone();

            // 1. A run that finished with `RoutineStatus::SkippedByGate`.
            skipped_run_id = data
                .routines
                .claim(saved_def.clone(), "manual:skip-1".into(), 101, None)
                .unwrap();
            let skipped = data.routines.get_mut(&skipped_run_id).unwrap();
            skipped.run.status = RoutineStatus::SkippedByGate;
            skipped.run.gate_exit_code = Some(7);
            skipped.run.error = Some("Skipped by gate command (exit 7).".into());
            skipped.run.output = Some("no inbox items".into());

            // 2. A run currently in `PreflightPhase::GateStarted`.
            gate_started_run_id = data
                .routines
                .claim(saved_def.clone(), "manual:gate-started-2".into(), 102, None)
                .unwrap();
            let started = data.routines.get_mut(&gate_started_run_id).unwrap();
            started.run.status = RoutineStatus::Starting;
            started.preflight_phase = Some(PreflightPhase::GateStarted);
            started.preflight_attempt = Some("routine:gate-attempt-2".into());

            // 3. A run with completed preflight (`PreflightPhase::Ready`), not yet sent.
            ready_run_id = data
                .routines
                .claim(saved_def, "manual:ready-3".into(), 103, None)
                .unwrap();
            let ready = data.routines.get_mut(&ready_run_id).unwrap();
            ready.run.status = RoutineStatus::Starting;
            ready.run.folder = Some(ready_wt.clone());
            ready.run.output = Some("gate ok".into());
            ready.preflight_phase = Some(PreflightPhase::Ready {
                folder: ready_wt.clone(),
            });
            ready.preflight_completed_folder = Some(ready_wt.clone());
            ready.preflight_attempt = Some("routine:ready-attempt-3".into());
        })
        .unwrap();
        db.reserve(100).unwrap();
        let initial = db.data.clone();
        drop(db);

        // Verify raw `ownership-v1.json` contains no `"skipped_by_gate"` string, carries
        // inline `gate_aware_revision` markers, and deserializes cleanly with the exact
        // legacy `ff7978a4` types (ignoring `checkout`, `gate_command`, `gate_authorized_by`,
        // and `gate_aware_revision`).
        let ledger_path = tmp.path().join(LEDGER);
        let raw_text = fs::read_to_string(&ledger_path).unwrap();
        assert!(
            !raw_text.contains("skipped_by_gate"),
            "ownership-v1.json must never contain SkippedByGate: {raw_text}"
        );
        let raw_value: Value = serde_json::from_str(&raw_text).unwrap();
        assert_eq!(
            raw_value
                .pointer(&format!(
                    "/routines/definitions/{routine_id}/{GATE_AWARE_REVISION_FIELD}"
                ))
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            raw_value
                .pointer(&format!(
                    "/routines/revisions/{routine_id}/0/{GATE_AWARE_REVISION_FIELD}"
                ))
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            raw_value
                .pointer(&format!(
                    "/routines/runs/0/definition/{GATE_AWARE_REVISION_FIELD}"
                ))
                .and_then(Value::as_u64),
            Some(1)
        );
        let mut legacy: LegacyFf7978a4Owned = serde_json::from_str(&raw_text).unwrap();
        assert_eq!(legacy.routines.runs.len(), 3);
        assert_eq!(
            legacy.routines.runs[0].run.status,
            LegacyFf7978a4Status::Cancelled
        );
        assert_eq!(
            legacy.routines.runs[1].run.status,
            LegacyFf7978a4Status::Interrupted,
            "active GateStarted run must appear terminal Interrupted to a rolled-back host"
        );
        assert_eq!(
            legacy.routines.runs[1].run.error.as_deref(),
            Some(GATE_RESTART_ERROR)
        );
        assert_eq!(
            legacy.routines.runs[2].run.status,
            LegacyFf7978a4Status::Starting
        );

        // Reopening on the new host restores the exact in-memory state (`initial`).
        assert!(Ledger::open(tmp.path()).unwrap().data == initial);

        // Now simulate the rolled-back `ff7978a4` host rewriting `ownership-v1.json`
        // (dropping unknown fields from `RoutineDefinition` / `RoutineRun` and advancing `reserved`),
        // leaving `routine-gates-v1.json` untouched on disk.
        legacy.reserved += 4096;
        fs::write(&ledger_path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let rewritten_text = fs::read_to_string(&ledger_path).unwrap();
        assert!(
            !rewritten_text.contains(GATE_AWARE_REVISION_FIELD),
            "legacy ff7978a4 rewrite naturally strips unknown gate_aware_revision field"
        );

        let upgraded = Ledger::open(tmp.path()).unwrap();
        assert_eq!(upgraded.data.reserved, legacy.reserved);
        let restored_def = &upgraded.data.routines.definitions[&routine_id];
        assert_eq!(restored_def.checkout, RoutineCheckout::Worktree);
        assert_eq!(
            restored_def.gate_command.as_deref(),
            Some("test -s inbox.log")
        );
        assert_eq!(restored_def.gate_timeout_seconds, Some(180));
        assert_eq!(
            restored_def.gate_authorized_by.as_deref(),
            Some("local-operator")
        );

        let restored_skipped = upgraded.data.routines.get(&skipped_run_id).unwrap();
        assert_eq!(restored_skipped.run.status, RoutineStatus::SkippedByGate);
        assert_eq!(restored_skipped.run.gate_exit_code, Some(7));
        assert_eq!(
            restored_skipped.run.error.as_deref(),
            Some("Skipped by gate command (exit 7).")
        );

        let restored_gate_started = upgraded.data.routines.get(&gate_started_run_id).unwrap();
        assert_eq!(
            restored_gate_started.preflight_phase,
            Some(PreflightPhase::GateStarted)
        );
        assert_eq!(
            restored_gate_started.preflight_attempt.as_deref(),
            Some("routine:gate-attempt-2")
        );

        let restored_ready = upgraded.data.routines.get(&ready_run_id).unwrap();
        assert_eq!(
            restored_ready.preflight_phase,
            Some(PreflightPhase::Ready { folder: ready_wt })
        );
        assert_eq!(
            restored_ready.preflight_attempt.as_deref(),
            Some("routine:ready-attempt-3")
        );
        assert_eq!(
            restored_ready.definition.checkout,
            RoutineCheckout::Worktree
        );
        assert_eq!(
            restored_ready.definition.gate_command.as_deref(),
            Some("test -s inbox.log")
        );
        assert_eq!(restored_ready.definition.gate_timeout_seconds, Some(180));
        assert_eq!(
            restored_ready.definition.gate_authorized_by.as_deref(),
            Some("local-operator")
        );
    }

    #[test]
    fn queued_execution_retains_gate_and_worktree_settings_after_legacy_rewrite() {
        use ox_desk_core::routines::{
            RoutineCheckout, RoutineDefinition, RoutineRoute, RoutineStatus,
        };

        let tmp = tempfile::tempdir().unwrap();
        let mut db = Ledger::open(tmp.path()).unwrap();
        let mut routine_id = String::new();
        let mut queued_rev1_id = String::new();
        let mut queued_rev2_id = String::new();

        db.change(|data| {
            let def = RoutineDefinition {
                steps: vec![],
                id: String::new(),
                revision: 0,
                title: "Queued gated routine".into(),
                instructions: "Run gated check.".into(),
                enabled: true,
                archived: false,
                owner: String::new(),
                project: None,
                folder: Some(tmp.path().to_path_buf()),
                checkout: RoutineCheckout::Worktree,
                gate_command: Some("test -s queued.flag".into()),
                gate_timeout_seconds: Some(0),
                gate_authorized_by: Some("local-operator".into()),
                schedule: None,
                event: None,
                primary: RoutineRoute {
                    route: Route::CODEX_SUBSCRIPTION,
                    access: ox_desk_core::runtime::Access::ReadOnly,
                    model: None,
                },
                backup: None,
                continuing: false,
                updated_at: 0,
                updated_by: String::new(),
            };
            routine_id = data
                .routines
                .save(def, "host-1", "local-operator", 200)
                .unwrap();
            let rev1 = data.routines.definitions[&routine_id].clone();
            queued_rev1_id = data
                .routines
                .claim(rev1.clone(), "manual:queued-rev1".into(), 201, None)
                .unwrap();

            // Advance the live routine to revision 2 without a gate/worktree and queue a second run,
            // ensuring the rev 1 queued execution still keeps its own snapshot across legacy rewrite.
            let mut rev2_edit = rev1;
            rev2_edit.checkout = RoutineCheckout::Folder;
            rev2_edit.gate_command = None;
            rev2_edit.gate_authorized_by = None;
            data.routines
                .save(rev2_edit, "host-1", "local-operator", 202)
                .unwrap();
            let rev2 = data.routines.definitions[&routine_id].clone();
            queued_rev2_id = data
                .routines
                .claim(rev2, "manual:queued-rev2".into(), 203, None)
                .unwrap();
        })
        .unwrap();
        drop(db);

        // Simulate an older host rewriting `ownership-v1.json` without `checkout`,
        // `gate_command`, `gate_authorized_by`, or `gate_aware_revision` on definitions,
        // revisions, or executions.
        let ledger_path = tmp.path().join(LEDGER);
        let mut raw_json: Value = serde_json::from_slice(&fs::read(&ledger_path).unwrap()).unwrap();
        let strip_gate_fields = |obj: &mut Map<String, Value>| {
            obj.remove("checkout");
            obj.remove("gate_command");
            obj.remove("gate_timeout_seconds");
            obj.remove("gate_authorized_by");
            obj.remove(GATE_AWARE_REVISION_FIELD);
        };
        if let Some(defs) = raw_json
            .pointer_mut("/routines/definitions")
            .and_then(Value::as_object_mut)
        {
            for val in defs.values_mut() {
                if let Some(obj) = val.as_object_mut() {
                    strip_gate_fields(obj);
                }
            }
        }
        if let Some(revs) = raw_json
            .pointer_mut("/routines/revisions")
            .and_then(Value::as_object_mut)
        {
            for arr in revs.values_mut().filter_map(Value::as_array_mut) {
                for val in arr {
                    if let Some(obj) = val.as_object_mut() {
                        strip_gate_fields(obj);
                    }
                }
            }
        }
        if let Some(runs) = raw_json
            .pointer_mut("/routines/runs")
            .and_then(Value::as_array_mut)
        {
            for entry in runs {
                if let Some(def_obj) = entry.get_mut("definition").and_then(Value::as_object_mut) {
                    strip_gate_fields(def_obj);
                }
            }
        }
        fs::write(&ledger_path, serde_json::to_vec(&raw_json).unwrap()).unwrap();

        let reopened = Ledger::open(tmp.path()).unwrap();
        let queued_rev1 = reopened.data.routines.get(&queued_rev1_id).unwrap();
        assert_eq!(queued_rev1.run.status, RoutineStatus::Queued);
        assert_eq!(queued_rev1.definition.checkout, RoutineCheckout::Worktree);
        assert_eq!(
            queued_rev1.definition.gate_command.as_deref(),
            Some("test -s queued.flag")
        );
        assert_eq!(queued_rev1.definition.gate_timeout_seconds, Some(0));
        assert_eq!(
            queued_rev1.definition.gate_authorized_by.as_deref(),
            Some("local-operator")
        );

        let queued_rev2 = reopened.data.routines.get(&queued_rev2_id).unwrap();
        assert_eq!(queued_rev2.run.status, RoutineStatus::Queued);
        assert_eq!(queued_rev2.definition.checkout, RoutineCheckout::Folder);
        assert_eq!(queued_rev2.definition.gate_command, None);
        assert_eq!(queued_rev2.definition.gate_timeout_seconds, None);
        assert_eq!(queued_rev2.definition.gate_authorized_by, None);
    }

    #[test]
    fn routine_extensions_survive_legacy_revision_edits_and_respect_explicit_gate_aware_removals() {
        use ox_desk_core::routines::{
            RoutineCheckout, RoutineDefinition, RoutineRoute, RoutineStatus,
        };

        let strip_gate_fields = |obj: &mut Map<String, Value>| {
            obj.remove("checkout");
            obj.remove("gate_command");
            obj.remove("gate_timeout_seconds");
            obj.remove("gate_authorized_by");
            obj.remove(GATE_AWARE_REVISION_FIELD);
        };
        let simulate_legacy_title_edit_and_claim =
            |ledger_path: &Path, routine_id: &str, new_title: &str, run_id: &str, now: i64| {
                let mut raw: Value =
                    serde_json::from_slice(&fs::read(ledger_path).unwrap()).unwrap();
                let new_rev = {
                    let def_obj = raw
                        .pointer_mut(&format!("/routines/definitions/{routine_id}"))
                        .and_then(Value::as_object_mut)
                        .expect("routine definition in ledger");
                    let next_rev = def_obj["revision"].as_u64().unwrap() + 1;
                    def_obj.insert("revision".into(), Value::from(next_rev));
                    def_obj.insert("title".into(), Value::String(new_title.into()));
                    def_obj.insert("updated_at".into(), Value::from(now));
                    strip_gate_fields(def_obj);
                    next_rev
                };
                let legacy_def_snapshot = raw
                    .pointer(&format!("/routines/definitions/{routine_id}"))
                    .unwrap()
                    .clone();
                if let Some(revs) = raw
                    .pointer_mut("/routines/revisions")
                    .and_then(Value::as_object_mut)
                {
                    for arr in revs.values_mut().filter_map(Value::as_array_mut) {
                        for val in arr.iter_mut() {
                            if let Some(obj) = val.as_object_mut() {
                                strip_gate_fields(obj);
                            }
                        }
                    }
                    if let Some(arr) = revs.get_mut(routine_id).and_then(Value::as_array_mut) {
                        arr.push(legacy_def_snapshot.clone());
                    }
                }
                if let Some(runs) = raw
                    .pointer_mut("/routines/runs")
                    .and_then(Value::as_array_mut)
                {
                    for entry in runs.iter_mut() {
                        if let Some(def_obj) =
                            entry.get_mut("definition").and_then(Value::as_object_mut)
                        {
                            strip_gate_fields(def_obj);
                        }
                    }
                }
                let runs_arr = raw
                    .pointer_mut("/routines/runs")
                    .and_then(Value::as_array_mut)
                    .expect("runs array");
                runs_arr.push(serde_json::json!({
                    "run": {
                        "id": run_id,
                        "routine": routine_id,
                        "revision": new_rev,
                        "occurrence": format!("legacy:{run_id}"),
                        "scheduled_at": now,
                        "event": null,
                        "status": "queued",
                        "thread": null,
                        "folder": legacy_def_snapshot.get("folder").cloned().unwrap_or(Value::Null),
                        "attempts": [],
                        "error": null,
                        "output": null,
                        "previous_thread": null,
                        "can_recover": false,
                        "recovered_from": null,
                    },
                    "definition": legacy_def_snapshot,
                    "baseline_turn": null,
                    "sent": false,
                    "cancelling": false,
                    "checkpoint": null,
                    "recovery_checkpoint": null,
                    "last_action": null,
                }));
                fs::write(ledger_path, serde_json::to_vec(&raw).unwrap()).unwrap();
                new_rev
            };

        let tmp = tempfile::tempdir().unwrap();
        let ledger_path = tmp.path().join(LEDGER);
        let sidecar_path = tmp.path().join(ROUTINE_GATES_SIDECAR);
        let mut db = Ledger::open(tmp.path()).unwrap();
        let mut routine_id = String::new();
        let mut historical_rev2_run_id = String::new();

        // Revision 1 (no gate) -> Revision 2 (gate + worktree configured on gate-aware host).
        db.change(|data| {
            let rev1_def = RoutineDefinition {
                steps: vec![],
                id: String::new(),
                revision: 0,
                title: "Nightly audit".into(),
                instructions: "Audit logs.".into(),
                enabled: true,
                archived: false,
                owner: String::new(),
                project: None,
                folder: Some(tmp.path().to_path_buf()),
                checkout: RoutineCheckout::Folder,
                gate_command: None,
                gate_timeout_seconds: None,
                gate_authorized_by: None,
                schedule: None,
                event: None,
                primary: RoutineRoute {
                    route: Route::CODEX_SUBSCRIPTION,
                    access: ox_desk_core::runtime::Access::ReadOnly,
                    model: None,
                },
                backup: None,
                continuing: false,
                updated_at: 0,
                updated_by: String::new(),
            };
            routine_id = data
                .routines
                .save(rev1_def, "host-1", "local-operator", 300)
                .unwrap();

            let mut rev2_def = data.routines.definitions[&routine_id].clone();
            rev2_def.checkout = RoutineCheckout::Worktree;
            rev2_def.gate_command = Some("test -s audit.ready".into());
            data.routines
                .save(rev2_def, "host-1", "local-operator", 301)
                .unwrap();
            let rev2 = data.routines.definitions[&routine_id].clone();
            assert_eq!(rev2.revision, 2);
            historical_rev2_run_id = data
                .routines
                .claim(rev2, "manual:rev2".into(), 302, None)
                .unwrap();
        })
        .unwrap();
        drop(db);

        // Save a copy of the rev-2 state directory to also exercise explicit clear at 2 -> 3 below.
        let branch_clear_dir = tempfile::tempdir().unwrap();
        fs::copy(&ledger_path, branch_clear_dir.path().join(LEDGER)).unwrap();
        fs::copy(
            &sidecar_path,
            branch_clear_dir.path().join(ROUTINE_GATES_SIDECAR),
        )
        .unwrap();

        // Case 1: Legacy host edits the routine's title (incrementing revision 2 -> 3 while
        // dropping `gate_command` and `checkout`) and queues a run at revision 3.
        let new_rev = simulate_legacy_title_edit_and_claim(
            &ledger_path,
            &routine_id,
            "Nightly audit (legacy rename)",
            "legacy-run-rev3",
            310,
        );
        assert_eq!(new_rev, 3);

        let upgraded = Ledger::open(tmp.path()).unwrap();
        let def_rev3 = &upgraded.data.routines.definitions[&routine_id];
        assert_eq!(def_rev3.revision, 3);
        assert_eq!(def_rev3.title, "Nightly audit (legacy rename)");
        assert_eq!(def_rev3.checkout, RoutineCheckout::Worktree);
        assert_eq!(
            def_rev3.gate_command.as_deref(),
            Some("test -s audit.ready")
        );
        assert_eq!(
            def_rev3.gate_authorized_by.as_deref(),
            Some("local-operator")
        );

        let legacy_exec_rev3 = upgraded.data.routines.get("legacy-run-rev3").unwrap();
        assert_eq!(legacy_exec_rev3.run.status, RoutineStatus::Queued);
        assert_eq!(legacy_exec_rev3.definition.revision, 3);
        assert_eq!(
            legacy_exec_rev3.definition.checkout,
            RoutineCheckout::Worktree
        );
        assert_eq!(
            legacy_exec_rev3.definition.gate_command.as_deref(),
            Some("test -s audit.ready")
        );
        assert_eq!(
            legacy_exec_rev3.definition.gate_authorized_by.as_deref(),
            Some("local-operator")
        );

        // Case 2: Starting from revision 2, a gate-aware host explicitly clears
        // `gate_command = None` and `checkout = Folder` (incrementing revision 2 -> 3).
        let clear_ledger_path = branch_clear_dir.path().join(LEDGER);
        let clear_sidecar_path = branch_clear_dir.path().join(ROUTINE_GATES_SIDECAR);
        let mut gate_aware = Ledger::open(branch_clear_dir.path()).unwrap();
        gate_aware
            .change(|data| {
                let mut clear_edit = data.routines.definitions[&routine_id].clone();
                assert_eq!(clear_edit.revision, 2);
                clear_edit.checkout = RoutineCheckout::Folder;
                clear_edit.gate_command = None;
                clear_edit.gate_authorized_by = None;
                data.routines
                    .save(clear_edit, "host-1", "local-operator", 320)
                    .unwrap();
                assert_eq!(data.routines.definitions[&routine_id].revision, 3);
            })
            .unwrap();
        drop(gate_aware);

        let reopened_after_clear = Ledger::open(branch_clear_dir.path()).unwrap();
        let cleared_rev3 = &reopened_after_clear.data.routines.definitions[&routine_id];
        assert_eq!(cleared_rev3.revision, 3);
        assert_eq!(cleared_rev3.checkout, RoutineCheckout::Folder);
        assert_eq!(cleared_rev3.gate_command, None);
        assert_eq!(cleared_rev3.gate_authorized_by, None);
        drop(reopened_after_clear);

        // Case 3: After the explicit clear at revision 3, a legacy host edits the title to
        // revision 4 and queues a run -> `Ledger::open` keeps them cleared (inheriting rev 3, not rev 2).
        let rev4 = simulate_legacy_title_edit_and_claim(
            &clear_ledger_path,
            &routine_id,
            "Nightly audit (legacy rename after clear)",
            "legacy-run-rev4",
            330,
        );
        assert_eq!(rev4, 4);

        let mut reopened_rev4 = Ledger::open(branch_clear_dir.path()).unwrap();
        let def_rev4 = &reopened_rev4.data.routines.definitions[&routine_id];
        assert_eq!(def_rev4.revision, 4);
        assert_eq!(def_rev4.title, "Nightly audit (legacy rename after clear)");
        assert_eq!(def_rev4.checkout, RoutineCheckout::Folder);
        assert_eq!(def_rev4.gate_command, None);
        assert_eq!(def_rev4.gate_authorized_by, None);

        let legacy_exec_rev4 = reopened_rev4.data.routines.get("legacy-run-rev4").unwrap();
        assert_eq!(legacy_exec_rev4.definition.revision, 4);
        assert_eq!(
            legacy_exec_rev4.definition.checkout,
            RoutineCheckout::Folder
        );
        assert_eq!(legacy_exec_rev4.definition.gate_command, None);
        assert_eq!(legacy_exec_rev4.definition.gate_authorized_by, None);

        // Historical revision 2 run still retains its own recorded gate/worktree snapshot.
        let hist_rev2 = reopened_rev4
            .data
            .routines
            .get(&historical_rev2_run_id)
            .unwrap();
        assert_eq!(hist_rev2.definition.checkout, RoutineCheckout::Worktree);
        assert_eq!(
            hist_rev2.definition.gate_command.as_deref(),
            Some("test -s audit.ready")
        );

        // Deleting the routine prunes its `definitions` sidecar record while preserving
        // historical run sidecar records.
        reopened_rev4
            .change(|data| {
                data.routines.definitions.remove(&routine_id);
                data.routines.revisions.remove(&routine_id);
            })
            .unwrap();
        drop(reopened_rev4);

        let sidecar_json: Value =
            serde_json::from_slice(&fs::read(&clear_sidecar_path).unwrap()).unwrap();
        assert!(
            sidecar_json.get("definitions").is_none(),
            "deleted routine must be pruned from sidecar definitions: {sidecar_json}"
        );
        assert!(
            sidecar_json
                .pointer(&format!("/runs/{historical_rev2_run_id}"))
                .is_some(),
            "historical run record must remain in sidecar runs: {sidecar_json}"
        );
    }

    #[test]
    fn crashed_gate_saves_never_collide_with_identical_legacy_saves_and_preserve_b_to_c_commits() {
        use crate::routines::PreflightPhase;
        use ox_desk_core::routines::{
            RoutineCheckout, RoutineDefinition, RoutineRoute, RoutineStatus,
        };

        let strip_gate_fields = |obj: &mut Map<String, Value>| {
            obj.remove("checkout");
            obj.remove("gate_command");
            obj.remove("gate_timeout_seconds");
            obj.remove("gate_authorized_by");
            obj.remove(GATE_AWARE_REVISION_FIELD);
        };
        let strip_all_ledger_gate_fields = |ledger_path: &Path| {
            let mut raw: Value = serde_json::from_slice(&fs::read(ledger_path).unwrap()).unwrap();
            if let Some(defs) = raw
                .pointer_mut("/routines/definitions")
                .and_then(Value::as_object_mut)
            {
                for val in defs.values_mut() {
                    if let Some(obj) = val.as_object_mut() {
                        strip_gate_fields(obj);
                    }
                }
            }
            if let Some(revs) = raw
                .pointer_mut("/routines/revisions")
                .and_then(Value::as_object_mut)
            {
                for arr in revs.values_mut().filter_map(Value::as_array_mut) {
                    for val in arr.iter_mut() {
                        if let Some(obj) = val.as_object_mut() {
                            strip_gate_fields(obj);
                        }
                    }
                }
            }
            if let Some(runs) = raw
                .pointer_mut("/routines/runs")
                .and_then(Value::as_array_mut)
            {
                for entry in runs.iter_mut() {
                    if let Some(def_obj) =
                        entry.get_mut("definition").and_then(Value::as_object_mut)
                    {
                        strip_gate_fields(def_obj);
                    }
                }
            }
            fs::write(ledger_path, serde_json::to_vec(&raw).unwrap()).unwrap();
        };
        // Simulates a legacy `ff7978a4` save that produces the EXACT same legacy-visible
        // fields (`title`, `instructions`, `folder`, `owner`, `updated_by`, and second-resolution
        // `updated_at`) as a crashed gate-aware save, plus queues an Execution at `next_rev`.
        let simulate_legacy_save_and_claim =
            |ledger_path: &Path,
             routine_id: &str,
             new_title: Option<&str>,
             caller: &str,
             now: i64,
             run_id: &str| {
                let mut raw: Value =
                    serde_json::from_slice(&fs::read(ledger_path).unwrap()).unwrap();
                let new_rev = {
                    let def_obj = raw
                        .pointer_mut(&format!("/routines/definitions/{routine_id}"))
                        .and_then(Value::as_object_mut)
                        .expect("routine definition in ledger");
                    let next_rev = def_obj["revision"].as_u64().unwrap() + 1;
                    def_obj.insert("revision".into(), Value::from(next_rev));
                    if let Some(title) = new_title {
                        def_obj.insert("title".into(), Value::String(title.into()));
                    }
                    def_obj.insert("updated_by".into(), Value::String(caller.into()));
                    def_obj.insert("updated_at".into(), Value::from(now));
                    strip_gate_fields(def_obj);
                    next_rev
                };
                let legacy_def_snapshot = raw
                    .pointer(&format!("/routines/definitions/{routine_id}"))
                    .unwrap()
                    .clone();
                if let Some(revs) = raw
                    .pointer_mut("/routines/revisions")
                    .and_then(Value::as_object_mut)
                {
                    for arr in revs.values_mut().filter_map(Value::as_array_mut) {
                        for val in arr.iter_mut() {
                            if let Some(obj) = val.as_object_mut() {
                                strip_gate_fields(obj);
                            }
                        }
                    }
                    if let Some(arr) = revs.get_mut(routine_id).and_then(Value::as_array_mut) {
                        arr.push(legacy_def_snapshot.clone());
                    }
                }
                if let Some(runs) = raw
                    .pointer_mut("/routines/runs")
                    .and_then(Value::as_array_mut)
                {
                    for entry in runs.iter_mut() {
                        if let Some(def_obj) =
                            entry.get_mut("definition").and_then(Value::as_object_mut)
                        {
                            strip_gate_fields(def_obj);
                        }
                    }
                }
                let runs_arr = raw
                    .pointer_mut("/routines/runs")
                    .and_then(Value::as_array_mut)
                    .expect("runs array");
                runs_arr.push(serde_json::json!({
                    "run": {
                        "id": run_id,
                        "routine": routine_id,
                        "revision": new_rev,
                        "occurrence": format!("legacy:{run_id}"),
                        "scheduled_at": now,
                        "event": null,
                        "status": "queued",
                        "thread": null,
                        "folder": legacy_def_snapshot.get("folder").cloned().unwrap_or(Value::Null),
                        "attempts": [],
                        "error": null,
                        "output": null,
                        "previous_thread": null,
                        "can_recover": false,
                        "recovered_from": null,
                    },
                    "definition": legacy_def_snapshot,
                    "baseline_turn": null,
                    "sent": false,
                    "cancelling": false,
                    "checkpoint": null,
                    "recovery_checkpoint": null,
                    "last_action": null,
                }));
                fs::write(ledger_path, serde_json::to_vec(&raw).unwrap()).unwrap();
                new_rev
            };

        let make_base_def = |folder: PathBuf, title: &str| RoutineDefinition {
            steps: vec![],
            id: String::new(),
            revision: 0,
            title: title.into(),
            instructions: "Inspect alerts.".into(),
            enabled: true,
            archived: false,
            owner: String::new(),
            project: None,
            folder: Some(folder),
            checkout: RoutineCheckout::Folder,
            gate_command: None,
            gate_timeout_seconds: None,
            gate_authorized_by: None,
            schedule: None,
            event: None,
            primary: RoutineRoute {
                route: Route::CODEX_SUBSCRIPTION,
                access: ox_desk_core::runtime::Access::ReadOnly,
                model: None,
            },
            backup: None,
            continuing: false,
            updated_at: 0,
            updated_by: String::new(),
        };

        // =========================================================================
        // 1. Crash between Step A and Step B during an explicit gate clear (rev 2 -> rev 3),
        //    followed by a legacy save at rev 3 with IDENTICAL legacy-visible fields,
        //    IDENTICAL caller ("local-operator"), and IDENTICAL `updated_at` (510).
        //    The uncommitted clear MUST NEVER be accepted across `definitions`,
        //    `revisions`, or `Execution.definition`.
        // =========================================================================
        let clear_crash_dir = tempfile::tempdir().unwrap();
        let clear_ledger_path = clear_crash_dir.path().join(LEDGER);
        let clear_sidecar_path = clear_crash_dir.path().join(ROUTINE_GATES_SIDECAR);
        let mut routine_live_gate = String::new();
        let mut preflight_run_live = String::new();
        {
            let mut db = Ledger::open(clear_crash_dir.path()).unwrap();
            db.change(|data| {
                let rev1 = make_base_def(clear_crash_dir.path().to_path_buf(), "Live gate check");
                routine_live_gate = data
                    .routines
                    .save(rev1, "host-1", "local-operator", 500)
                    .unwrap();
                let mut rev2 = data.routines.definitions[&routine_live_gate].clone();
                rev2.checkout = RoutineCheckout::Worktree;
                rev2.gate_command = Some("test -s live.gate".into());
                data.routines
                    .save(rev2, "host-1", "local-operator", 501)
                    .unwrap();
                let saved_rev2 = data.routines.definitions[&routine_live_gate].clone();
                assert_eq!(saved_rev2.revision, 2);
                preflight_run_live = data
                    .routines
                    .claim(saved_rev2, "manual:rev2-preflight".into(), 502, None)
                    .unwrap();
            })
            .unwrap();
        }

        // Snapshot rev 2 to also test Step B -> Step C crash and clean committed saves below.
        let b_to_c_clear_dir = tempfile::tempdir().unwrap();
        fs::copy(&clear_ledger_path, b_to_c_clear_dir.path().join(LEDGER)).unwrap();
        fs::copy(
            &clear_sidecar_path,
            b_to_c_clear_dir.path().join(ROUTINE_GATES_SIDECAR),
        )
        .unwrap();

        // Advance `preflight_run_live` to `GateStarted` in the same transaction so Step A
        // actually writes `routine-gates-v1.json`, and crash right BEFORE Step B writes
        // `ownership-v1.json`.
        {
            let mut crashing = Ledger::open(clear_crash_dir.path()).unwrap();
            crashing.simulated_crash_after_writes = Some(1);
            let err = crashing
                .change(|data| {
                    let run_entry = data.routines.get_mut(&preflight_run_live).unwrap();
                    run_entry.run.status = RoutineStatus::Starting;
                    run_entry.preflight_phase = Some(PreflightPhase::GateStarted);
                    run_entry.preflight_attempt = Some("routine:attempt-a-b-clear".into());

                    let mut rev3_clear = data.routines.definitions[&routine_live_gate].clone();
                    rev3_clear.checkout = RoutineCheckout::Folder;
                    rev3_clear.gate_command = None;
                    rev3_clear.gate_authorized_by = None;
                    data.routines
                        .save(rev3_clear, "host-1", "local-operator", 510)
                        .unwrap();
                })
                .unwrap_err();
            assert!(
                err.to_string()
                    .contains("simulated crash after sidecar write-ahead"),
                "expected crash strictly between Step A and Step B: {err}"
            );
        }

        // Confirm Step A wrote run preflight marker to `routine-gates-v1.json` WITHOUT any
        // uncommitted rev 3 entry in `sidecar.definitions`.
        let on_disk_sidecar: Value =
            serde_json::from_slice(&fs::read(&clear_sidecar_path).unwrap()).unwrap();
        assert!(
            on_disk_sidecar
                .pointer(&format!("/runs/{preflight_run_live}/preflight_phase"))
                .is_some(),
            "Step A must persist run preflight marker: {on_disk_sidecar}"
        );
        assert!(
            on_disk_sidecar
                .pointer(&format!("/definitions/{routine_live_gate}/3"))
                .is_none(),
            "Step A must NEVER write uncommitted rev 3 to sidecar definitions: {on_disk_sidecar}"
        );

        // Legacy host now saves rev 3 with IDENTICAL legacy-visible fields (`new_title = None`),
        // IDENTICAL caller `"local-operator"`, and IDENTICAL second-resolution `updated_at = 510`!
        let legacy_rev = simulate_legacy_save_and_claim(
            &clear_ledger_path,
            &routine_live_gate,
            None,
            "local-operator",
            510,
            "legacy-identical-crashed-clear-rev3",
        );
        assert_eq!(legacy_rev, 3);

        let upgraded_after_clear_crash = Ledger::open(clear_crash_dir.path()).unwrap();
        let live_def = &upgraded_after_clear_crash.data.routines.definitions[&routine_live_gate];
        assert_eq!(live_def.revision, 3);
        assert_eq!(live_def.title, "Live gate check");
        assert_eq!(live_def.updated_by, "local-operator");
        assert_eq!(live_def.updated_at, 510);
        assert_eq!(live_def.checkout, RoutineCheckout::Worktree);
        assert_eq!(live_def.gate_command.as_deref(), Some("test -s live.gate"));
        assert_eq!(
            live_def.gate_authorized_by.as_deref(),
            Some("local-operator")
        );

        let live_revs = &upgraded_after_clear_crash.data.routines.revisions[&routine_live_gate];
        assert_eq!(live_revs.len(), 3);
        assert_eq!(live_revs[0].revision, 1);
        assert_eq!(live_revs[0].checkout, RoutineCheckout::Folder);
        assert_eq!(live_revs[0].gate_command, None);
        for rev_entry in &live_revs[1..] {
            assert_eq!(rev_entry.checkout, RoutineCheckout::Worktree);
            assert_eq!(rev_entry.gate_command.as_deref(), Some("test -s live.gate"));
            assert_eq!(
                rev_entry.gate_authorized_by.as_deref(),
                Some("local-operator")
            );
        }

        let exec_after_clear_crash = upgraded_after_clear_crash
            .data
            .routines
            .get("legacy-identical-crashed-clear-rev3")
            .unwrap();
        assert_eq!(exec_after_clear_crash.run.status, RoutineStatus::Queued);
        assert_eq!(exec_after_clear_crash.definition.revision, 3);
        assert_eq!(
            exec_after_clear_crash.definition.checkout,
            RoutineCheckout::Worktree
        );
        assert_eq!(
            exec_after_clear_crash.definition.gate_command.as_deref(),
            Some("test -s live.gate")
        );
        assert_eq!(
            exec_after_clear_crash
                .definition
                .gate_authorized_by
                .as_deref(),
            Some("local-operator")
        );
        drop(upgraded_after_clear_crash);

        // Even if legacy advances to rev 4 AND rev 3 is completely absent from `revisions`
        // (no committed rev 3 record in `ownership-v1.json`), rev 4 still inherits committed
        // rev 2 because uncommitted rev 3 was never written to `routine-gates-v1.json`.
        let legacy_rev4 = simulate_legacy_save_and_claim(
            &clear_ledger_path,
            &routine_live_gate,
            None,
            "local-operator",
            510,
            "legacy-identical-crashed-clear-rev4",
        );
        assert_eq!(legacy_rev4, 4);
        {
            let mut raw: Value =
                serde_json::from_slice(&fs::read(&clear_ledger_path).unwrap()).unwrap();
            if let Some(arr) = raw
                .pointer_mut(&format!("/routines/revisions/{routine_live_gate}"))
                .and_then(Value::as_array_mut)
            {
                arr.retain(|entry| entry.get("revision").and_then(Value::as_u64) != Some(3));
            }
            if let Some(runs) = raw
                .pointer_mut("/routines/runs")
                .and_then(Value::as_array_mut)
            {
                runs.retain(|entry| {
                    entry.pointer("/run/revision").and_then(Value::as_u64) != Some(3)
                });
            }
            fs::write(&clear_ledger_path, serde_json::to_vec(&raw).unwrap()).unwrap();
        }
        let upgraded_rev4 = Ledger::open(clear_crash_dir.path()).unwrap();
        assert_eq!(
            upgraded_rev4.data.routines.definitions[&routine_live_gate]
                .gate_command
                .as_deref(),
            Some("test -s live.gate")
        );
        assert_eq!(
            upgraded_rev4
                .data
                .routines
                .get("legacy-identical-crashed-clear-rev4")
                .unwrap()
                .definition
                .gate_command
                .as_deref(),
            Some("test -s live.gate")
        );
        drop(upgraded_rev4);

        // =========================================================================
        // 2. Crash between Step A and Step B during a gate addition (rev 2 -> rev 3),
        //    followed by a legacy save at rev 3 with IDENTICAL legacy-visible fields,
        //    IDENTICAL caller ("local-operator"), and IDENTICAL `updated_at` (610).
        //    The uncommitted gate addition MUST NEVER be accepted across `definitions`,
        //    `revisions`, or `Execution.definition`.
        // =========================================================================
        let add_crash_dir = tempfile::tempdir().unwrap();
        let add_ledger_path = add_crash_dir.path().join(LEDGER);
        let add_sidecar_path = add_crash_dir.path().join(ROUTINE_GATES_SIDECAR);
        let mut routine_cleared_gate = String::new();
        let mut preflight_run_rev1 = String::new();
        {
            let mut db = Ledger::open(add_crash_dir.path()).unwrap();
            db.change(|data| {
                // Rev 1 had a gate; rev 2 explicitly cleared it.
                let mut rev1 =
                    make_base_def(add_crash_dir.path().to_path_buf(), "Cleared gate check");
                rev1.checkout = RoutineCheckout::Worktree;
                rev1.gate_command = Some("test -s old-rev1.gate".into());
                routine_cleared_gate = data
                    .routines
                    .save(rev1, "host-1", "local-operator", 600)
                    .unwrap();
                let saved_rev1 = data.routines.definitions[&routine_cleared_gate].clone();
                preflight_run_rev1 = data
                    .routines
                    .claim(saved_rev1, "manual:rev1-preflight".into(), 600, None)
                    .unwrap();

                let mut rev2_clear = data.routines.definitions[&routine_cleared_gate].clone();
                rev2_clear.checkout = RoutineCheckout::Folder;
                rev2_clear.gate_command = None;
                rev2_clear.gate_authorized_by = None;
                data.routines
                    .save(rev2_clear, "host-1", "local-operator", 601)
                    .unwrap();
                assert_eq!(data.routines.definitions[&routine_cleared_gate].revision, 2);
            })
            .unwrap();
        }

        // Snapshot rev 2 to also test Step B -> Step C crash for gate addition below.
        let b_to_c_add_dir = tempfile::tempdir().unwrap();
        fs::copy(&add_ledger_path, b_to_c_add_dir.path().join(LEDGER)).unwrap();
        fs::copy(
            &add_sidecar_path,
            b_to_c_add_dir.path().join(ROUTINE_GATES_SIDECAR),
        )
        .unwrap();

        // Advance `preflight_run_rev1` to `GateStarted` so Step A writes `routine-gates-v1.json`,
        // while attempting to save rev 3 (adding a gate) at `now = 610`, crashing before Step B.
        {
            let mut crashing = Ledger::open(add_crash_dir.path()).unwrap();
            crashing.simulated_crash_after_writes = Some(1);
            let err = crashing
                .change(|data| {
                    let run_entry = data.routines.get_mut(&preflight_run_rev1).unwrap();
                    run_entry.run.status = RoutineStatus::Starting;
                    run_entry.preflight_phase = Some(PreflightPhase::GateStarted);
                    run_entry.preflight_attempt = Some("routine:attempt-a-b-add".into());

                    let mut rev3_add = data.routines.definitions[&routine_cleared_gate].clone();
                    rev3_add.checkout = RoutineCheckout::Worktree;
                    rev3_add.gate_command = Some("test -s uncommitted-rev3.gate".into());
                    data.routines
                        .save(rev3_add, "host-1", "local-operator", 610)
                        .unwrap();
                })
                .unwrap_err();
            assert!(
                err.to_string()
                    .contains("simulated crash after sidecar write-ahead"),
                "expected crash strictly between Step A and Step B: {err}"
            );
        }

        let add_sidecar_json: Value =
            serde_json::from_slice(&fs::read(&add_sidecar_path).unwrap()).unwrap();
        assert!(
            add_sidecar_json
                .pointer(&format!("/definitions/{routine_cleared_gate}/3"))
                .is_none(),
            "Step A must NEVER write uncommitted rev 3 gate addition to sidecar: {add_sidecar_json}"
        );

        // Legacy host saves rev 3 with IDENTICAL legacy-visible fields (`new_title = None`),
        // IDENTICAL caller `"local-operator"`, and IDENTICAL `updated_at = 610`!
        let legacy_add_rev = simulate_legacy_save_and_claim(
            &add_ledger_path,
            &routine_cleared_gate,
            None,
            "local-operator",
            610,
            "legacy-identical-crashed-add-rev3",
        );
        assert_eq!(legacy_add_rev, 3);

        let upgraded_after_add_crash = Ledger::open(add_crash_dir.path()).unwrap();
        let cleared_def =
            &upgraded_after_add_crash.data.routines.definitions[&routine_cleared_gate];
        assert_eq!(cleared_def.revision, 3);
        assert_eq!(cleared_def.title, "Cleared gate check");
        assert_eq!(cleared_def.updated_by, "local-operator");
        assert_eq!(cleared_def.updated_at, 610);
        assert_eq!(cleared_def.checkout, RoutineCheckout::Folder);
        assert_eq!(cleared_def.gate_command, None);
        assert_eq!(cleared_def.gate_authorized_by, None);

        let cleared_revs = &upgraded_after_add_crash.data.routines.revisions[&routine_cleared_gate];
        assert_eq!(cleared_revs.len(), 3);
        assert_eq!(cleared_revs[0].revision, 1);
        assert_eq!(cleared_revs[0].checkout, RoutineCheckout::Worktree);
        assert_eq!(
            cleared_revs[0].gate_command.as_deref(),
            Some("test -s old-rev1.gate")
        );
        for rev_entry in &cleared_revs[1..] {
            assert_eq!(rev_entry.checkout, RoutineCheckout::Folder);
            assert_eq!(rev_entry.gate_command, None);
            assert_eq!(rev_entry.gate_authorized_by, None);
        }

        let exec_after_add_crash = upgraded_after_add_crash
            .data
            .routines
            .get("legacy-identical-crashed-add-rev3")
            .unwrap();
        assert_eq!(exec_after_add_crash.run.status, RoutineStatus::Queued);
        assert_eq!(exec_after_add_crash.definition.revision, 3);
        assert_eq!(
            exec_after_add_crash.definition.checkout,
            RoutineCheckout::Folder
        );
        assert_eq!(exec_after_add_crash.definition.gate_command, None);
        assert_eq!(exec_after_add_crash.definition.gate_authorized_by, None);
        drop(upgraded_after_add_crash);

        // =========================================================================
        // 3. Crash between Step B and Step C (`ownership-v1.json` committed with
        //    `gate_aware_revision`, `routine-gates-v1.json` NOT yet updated):
        //    BOTH explicit gate clear AND gate addition are preserved on `Ledger::open`
        //    across `definitions`, `revisions`, and `Execution.definition`, and host
        //    epoch startup (`begin`) heals the sidecar for future legacy edits!
        // =========================================================================

        // 3a. Explicit gate clear crashing between Step B and Step C:
        let mut b_to_c_clear_run_id = String::new();
        {
            let mut db = Ledger::open(b_to_c_clear_dir.path()).unwrap();
            // No run preflight markers change here, so Step A does 0 writes and write #1 is Step B.
            db.simulated_crash_after_writes = Some(1);
            let err = db
                .change(|data| {
                    let mut rev3_clear = data.routines.definitions[&routine_live_gate].clone();
                    rev3_clear.checkout = RoutineCheckout::Folder;
                    rev3_clear.gate_command = None;
                    rev3_clear.gate_authorized_by = None;
                    data.routines
                        .save(rev3_clear, "host-1", "local-operator", 700)
                        .unwrap();
                    let saved_rev3 = data.routines.definitions[&routine_live_gate].clone();
                    assert_eq!(saved_rev3.revision, 3);
                    b_to_c_clear_run_id = data
                        .routines
                        .claim(saved_rev3, "manual:b-to-c-clear-rev3".into(), 701, None)
                        .unwrap();
                })
                .unwrap_err();
            assert!(
                err.to_string()
                    .contains("simulated crash after ownership ledger commit"),
                "expected crash strictly between Step B and Step C: {err}"
            );
        }
        // Confirm sidecar on disk is still behind at rev 2 (does NOT have rev 3 yet).
        let stale_clear_sidecar: Value = serde_json::from_slice(
            &fs::read(b_to_c_clear_dir.path().join(ROUTINE_GATES_SIDECAR)).unwrap(),
        )
        .unwrap();
        assert!(
            stale_clear_sidecar
                .pointer(&format!("/definitions/{routine_live_gate}/3"))
                .is_none(),
            "Step C has not run yet after B->C crash: {stale_clear_sidecar}"
        );

        let mut reopened_b_to_c_clear = Ledger::open(b_to_c_clear_dir.path()).unwrap();
        let b_to_c_cleared_def =
            &reopened_b_to_c_clear.data.routines.definitions[&routine_live_gate];
        assert_eq!(b_to_c_cleared_def.revision, 3);
        assert_eq!(b_to_c_cleared_def.checkout, RoutineCheckout::Folder);
        assert_eq!(b_to_c_cleared_def.gate_command, None);
        assert_eq!(b_to_c_cleared_def.gate_authorized_by, None);
        let b_to_c_clear_revs = &reopened_b_to_c_clear.data.routines.revisions[&routine_live_gate];
        assert_eq!(b_to_c_clear_revs[1].revision, 2);
        assert_eq!(b_to_c_clear_revs[1].checkout, RoutineCheckout::Worktree);
        assert_eq!(
            b_to_c_clear_revs[1].gate_command.as_deref(),
            Some("test -s live.gate")
        );
        assert_eq!(b_to_c_clear_revs[2].revision, 3);
        assert_eq!(b_to_c_clear_revs[2].checkout, RoutineCheckout::Folder);
        assert_eq!(b_to_c_clear_revs[2].gate_command, None);
        let b_to_c_cleared_exec = reopened_b_to_c_clear
            .data
            .routines
            .get(&b_to_c_clear_run_id)
            .unwrap();
        assert_eq!(
            b_to_c_cleared_exec.definition.checkout,
            RoutineCheckout::Folder
        );
        assert_eq!(b_to_c_cleared_exec.definition.gate_command, None);

        // Starting the host epoch (`begin`) completes Step C so a subsequent legacy rewrite
        // also sees rev 3 as committed cleared.
        let seq = reopened_b_to_c_clear.data.reserved;
        reopened_b_to_c_clear.begin(seq).unwrap();
        drop(reopened_b_to_c_clear);
        strip_all_ledger_gate_fields(&b_to_c_clear_dir.path().join(LEDGER));
        let after_legacy_strip_clear = Ledger::open(b_to_c_clear_dir.path()).unwrap();
        assert_eq!(
            after_legacy_strip_clear.data.routines.definitions[&routine_live_gate].gate_command,
            None
        );
        assert_eq!(
            after_legacy_strip_clear
                .data
                .routines
                .get(&b_to_c_clear_run_id)
                .unwrap()
                .definition
                .gate_command,
            None
        );

        // 3b. Gate addition crashing between Step B and Step C:
        let mut b_to_c_add_run_id = String::new();
        {
            let mut db = Ledger::open(b_to_c_add_dir.path()).unwrap();
            db.simulated_crash_after_writes = Some(1);
            let err = db
                .change(|data| {
                    let mut rev3_add = data.routines.definitions[&routine_cleared_gate].clone();
                    rev3_add.checkout = RoutineCheckout::Worktree;
                    rev3_add.gate_command = Some("test -s committed-rev3.gate".into());
                    data.routines
                        .save(rev3_add, "host-1", "local-operator", 710)
                        .unwrap();
                    let saved_rev3 = data.routines.definitions[&routine_cleared_gate].clone();
                    assert_eq!(saved_rev3.revision, 3);
                    b_to_c_add_run_id = data
                        .routines
                        .claim(saved_rev3, "manual:b-to-c-add-rev3".into(), 711, None)
                        .unwrap();
                })
                .unwrap_err();
            assert!(
                err.to_string()
                    .contains("simulated crash after ownership ledger commit"),
                "expected crash strictly between Step B and Step C: {err}"
            );
        }
        let stale_add_sidecar: Value = serde_json::from_slice(
            &fs::read(b_to_c_add_dir.path().join(ROUTINE_GATES_SIDECAR)).unwrap(),
        )
        .unwrap();
        assert!(
            stale_add_sidecar
                .pointer(&format!("/definitions/{routine_cleared_gate}/3"))
                .is_none(),
            "Step C has not run yet after B->C crash: {stale_add_sidecar}"
        );

        let mut reopened_b_to_c_add = Ledger::open(b_to_c_add_dir.path()).unwrap();
        let b_to_c_added_def =
            &reopened_b_to_c_add.data.routines.definitions[&routine_cleared_gate];
        assert_eq!(b_to_c_added_def.revision, 3);
        assert_eq!(b_to_c_added_def.checkout, RoutineCheckout::Worktree);
        assert_eq!(
            b_to_c_added_def.gate_command.as_deref(),
            Some("test -s committed-rev3.gate")
        );
        assert_eq!(
            b_to_c_added_def.gate_authorized_by.as_deref(),
            Some("local-operator")
        );
        let b_to_c_add_revs = &reopened_b_to_c_add.data.routines.revisions[&routine_cleared_gate];
        assert_eq!(b_to_c_add_revs[1].revision, 2);
        assert_eq!(b_to_c_add_revs[1].checkout, RoutineCheckout::Folder);
        assert_eq!(b_to_c_add_revs[1].gate_command, None);
        assert_eq!(b_to_c_add_revs[2].revision, 3);
        assert_eq!(b_to_c_add_revs[2].checkout, RoutineCheckout::Worktree);
        assert_eq!(
            b_to_c_add_revs[2].gate_command.as_deref(),
            Some("test -s committed-rev3.gate")
        );
        let b_to_c_added_exec = reopened_b_to_c_add
            .data
            .routines
            .get(&b_to_c_add_run_id)
            .unwrap();
        assert_eq!(
            b_to_c_added_exec.definition.checkout,
            RoutineCheckout::Worktree
        );
        assert_eq!(
            b_to_c_added_exec.definition.gate_command.as_deref(),
            Some("test -s committed-rev3.gate")
        );
        assert_eq!(
            b_to_c_added_exec.definition.gate_authorized_by.as_deref(),
            Some("local-operator")
        );

        let seq = reopened_b_to_c_add.data.reserved;
        reopened_b_to_c_add.begin(seq).unwrap();
        drop(reopened_b_to_c_add);
        strip_all_ledger_gate_fields(&b_to_c_add_dir.path().join(LEDGER));
        let after_legacy_strip_add = Ledger::open(b_to_c_add_dir.path()).unwrap();
        assert_eq!(
            after_legacy_strip_add.data.routines.definitions[&routine_cleared_gate]
                .gate_command
                .as_deref(),
            Some("test -s committed-rev3.gate")
        );
        assert_eq!(
            after_legacy_strip_add
                .data
                .routines
                .get(&b_to_c_add_run_id)
                .unwrap()
                .definition
                .gate_command
                .as_deref(),
            Some("test -s committed-rev3.gate")
        );
    }
}
