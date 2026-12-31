//! Host-side real-time Execution Planner (`Action::BuildExecutionPlan`) and
//! Evidence-Backed Memory lifecycle actions (`Action::ManageMemoryLifecycle`).
//!
//! Strictly read-only for `BuildExecutionPlan` (never starts turns or modifies billing).

use super::*;
use ox_desk_core::{
    planner::{
        ExecutionPlan, ExecutionPlanRequest, PlannerHostCandidate, PlannerInputs,
        build_execution_plan,
    },
    portable_task::MemoryLifecycleAction,
    runtime::Route,
};
use ox_memory::{Kind, MemoryStore, ReverifyOutcome, Sensitivity, now_secs};
use std::collections::{BTreeSet, HashMap, VecDeque};

const MAX_COMPLETED_MEMORY_RECEIPTS: usize = 256;

struct InFlightMemoryMutation {
    client_id: u64,
    op: MemoryLifecycleAction,
}

#[derive(Default)]
pub(crate) struct MemoryMutationTracker {
    in_flight: HashMap<(Scope, String), InFlightMemoryMutation>,
    completed: VecDeque<((Scope, String), MemoryLifecycleAction, Server)>,
}

impl MemoryMutationTracker {
    pub(crate) fn in_flight_count(&self) -> usize {
        self.in_flight.len()
    }
}

struct PlanJob {
    client_id: u64,
    req_id: String,
    scope: Scope,
    has_existing_session: bool,
    current_model: Option<String>,
    draft_hint: String,
    host_info: wire::HostInfo,
    host_id: String,
    host_dir: PathBuf,
    config: RuntimeConfig,
}

impl Engine {
    pub(super) fn handle_build_execution_plan(
        &mut self,
        client_id: u64,
        req_id: String,
        scope: Scope,
        request: ExecutionPlanRequest,
    ) -> io::Result<()> {
        if !request.is_valid() {
            return self.reply(
                client_id,
                Server::Error {
                    id: Some(req_id),
                    message: "Invalid execution plan request.".into(),
                },
            );
        }
        let current_model = self.running.get(&scope).and_then(|live| {
            let model = live.store.options(request.thread.as_deref()).model;
            (!model.trim().is_empty()).then_some(model)
        });
        let job = PlanJob {
            client_id,
            req_id: req_id.clone(),
            scope,
            has_existing_session: request.thread.is_some(),
            current_model,
            draft_hint: request.draft_hint.unwrap_or_default(),
            host_info: self.host_info(),
            host_id: self.host_id.to_string(),
            host_dir: self.host_dir.clone(),
            config: self.config.clone(),
        };
        let tx = self.tx.clone();
        let spawn = thread::Builder::new()
            .name("ox-exec-planner".into())
            .spawn(move || {
                let plan = compute_execution_plan(&job);
                let frame = Server::ExecutionPlan {
                    id: job.req_id,
                    scope: job.scope,
                    plan: Box::new(plan),
                };
                let _ = tx.send(Message::Discovered(job.client_id, Box::new(frame)));
            });
        if let Err(error) = spawn {
            return self.reply(
                client_id,
                Server::Error {
                    id: Some(req_id),
                    message: format!("Could not compute execution plan: {error}"),
                },
            );
        }
        Ok(())
    }

    pub(super) fn handle_memory_lifecycle(
        &mut self,
        client_id: u64,
        req_id: String,
        scope: Scope,
        thread: Option<String>,
        op: MemoryLifecycleAction,
    ) -> io::Result<()> {
        if thread
            .as_deref()
            .is_some_and(|t| t.is_empty() || t.len() > 256 || t.chars().any(char::is_control))
            || !op.is_valid()
        {
            return self.reply(
                client_id,
                Server::Error {
                    id: Some(req_id),
                    message: "Invalid memory lifecycle action.".into(),
                },
            );
        }
        let op_key = (scope.clone(), req_id.clone());
        if let Some(existing) = self.memory_mutations.in_flight.get_mut(&op_key) {
            if existing.op != op {
                return self.reply(
                    client_id,
                    Server::Error {
                        id: Some(req_id),
                        message: "Action ID was reused for a different request".into(),
                    },
                );
            }
            if client_id > existing.client_id || !self.clients.contains_key(&existing.client_id) {
                existing.client_id = client_id;
            }
            return Ok(());
        }
        if let Some((_, recorded_op, recorded_frame)) = self
            .memory_mutations
            .completed
            .iter()
            .find(|(k, _, _)| k == &op_key)
        {
            if recorded_op != &op {
                return self.reply(
                    client_id,
                    Server::Error {
                        id: Some(req_id),
                        message: "Action ID was reused for a different request".into(),
                    },
                );
            }
            return self.reply(client_id, recorded_frame.clone());
        }
        if self.draining.is_some() || self.update_reserved() {
            return self.reply(
                client_id,
                Server::Error {
                    id: Some(req_id),
                    message: crate::handover::REFUSAL.into(),
                },
            );
        }
        // Register in-flight mutation synchronously before spawning so drain and replacement
        // accounting immediately observe the mutation until completion is processed.
        self.memory_mutations.in_flight.insert(
            op_key.clone(),
            InFlightMemoryMutation {
                client_id,
                op: op.clone(),
            },
        );
        let host_dir = self.host_dir.clone();
        let host_id = self.host_id.to_string();
        let host_name = self
            .host_info()
            .name
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| host_id.clone());
        let has_gpu = self
            .host_info()
            .resources
            .as_ref()
            .is_some_and(|r| !r.gpus.is_empty());
        let config = self.config.clone();
        let tx = self.tx.clone();
        let err_id = req_id.clone();
        let spawn = thread::Builder::new()
            .name("ox-memory-lifecycle".into())
            .spawn(move || {
                struct CompletionGuard {
                    tx: SyncSender<Message>,
                    scope: Scope,
                    req_id: String,
                    sent: bool,
                }
                impl Drop for CompletionGuard {
                    fn drop(&mut self) {
                        if !self.sent {
                            let frame = Server::Error {
                                id: Some(self.req_id.clone()),
                                message: "Memory lifecycle worker terminated unexpectedly.".into(),
                            };
                            let _ = self.tx.send(Message::MemoryLifecycleDone {
                                scope: self.scope.clone(),
                                req_id: self.req_id.clone(),
                                frame: Box::new(frame),
                            });
                        }
                    }
                }
                let mut guard = CompletionGuard {
                    tx,
                    scope: scope.clone(),
                    req_id: req_id.clone(),
                    sent: false,
                };
                let mut extra_caps: Vec<String> = config
                    .installed_runtimes()
                    .into_iter()
                    .map(|rt| rt.executable().to_owned())
                    .collect();
                if has_gpu {
                    extra_caps.push("gpu".into());
                }
                let caps = ox_memory::detect_local_capabilities(extra_caps);
                let store = MemoryStore::open(ox_memory::store_path_for(&host_dir));
                let project_id = ox_memory::canonical_project_id(&scope.project);
                let now = now_secs();
                let frame = match apply_memory_lifecycle(
                    &store,
                    &project_id,
                    &host_id,
                    &host_name,
                    &caps,
                    now,
                    op,
                ) {
                    Ok((entry_id, status, stale_reason)) => Server::MemoryLifecycle {
                        id: req_id.clone(),
                        scope: scope.clone(),
                        entry_id,
                        status,
                        stale_reason,
                    },
                    Err(message) => Server::Error {
                        id: Some(req_id.clone()),
                        message,
                    },
                };
                guard.sent = true;
                let _ = guard.tx.send(Message::MemoryLifecycleDone {
                    scope,
                    req_id,
                    frame: Box::new(frame),
                });
            });
        if let Err(error) = spawn {
            self.memory_mutations.in_flight.remove(&op_key);
            return self.reply(
                client_id,
                Server::Error {
                    id: Some(err_id),
                    message: format!("Could not update memory freshness: {error}"),
                },
            );
        }
        Ok(())
    }

    pub(super) fn finish_memory_lifecycle(
        &mut self,
        scope: Scope,
        req_id: String,
        frame: Server,
    ) -> io::Result<()> {
        let op_key = (scope, req_id);
        let Some(in_flight) = self.memory_mutations.in_flight.remove(&op_key) else {
            return Ok(());
        };
        if matches!(frame, Server::MemoryLifecycle { .. }) {
            if self.memory_mutations.completed.len() >= MAX_COMPLETED_MEMORY_RECEIPTS {
                self.memory_mutations.completed.pop_front();
            }
            self.memory_mutations
                .completed
                .push_back((op_key, in_flight.op, frame.clone()));
        }
        if self.clients.contains_key(&in_flight.client_id) {
            self.reply(in_flight.client_id, frame)?;
        }
        Ok(())
    }
}

fn apply_memory_lifecycle(
    store: &MemoryStore,
    project_id: &str,
    host_id: &str,
    host_display_name: &str,
    caps: &BTreeSet<String>,
    now: i64,
    op: MemoryLifecycleAction,
) -> Result<(String, String, Option<String>), String> {
    match op {
        MemoryLifecycleAction::Reverify { id } => {
            match store
                .reverify_for_project(project_id, &id, host_id, Some(caps), now)
                .map_err(|e| e.to_string())?
            {
                ReverifyOutcome::Verified(entry) => Ok((entry.id, "verified".into(), None)),
                ReverifyOutcome::StillStale { entry, reason } => {
                    let display_reason = if host_display_name != host_id
                        && !host_display_name.trim().is_empty()
                        && let Some(cap) = entry.applies_to_capability.as_deref()
                    {
                        format!("Capability '{cap}' is still unavailable on {host_display_name}.")
                    } else {
                        reason
                    };
                    Ok((entry.id, "still_stale".into(), Some(display_reason)))
                }
            }
        }
        MemoryLifecycleAction::Keep { id } => {
            let entry = store
                .keep_fresh_for_project(project_id, &id, host_id)
                .map_err(|e| e.to_string())?;
            Ok((entry.id, "kept".into(), None))
        }
        MemoryLifecycleAction::Update {
            id,
            expected_seq,
            text,
        } => {
            let outcome = store
                .edit_for_project(project_id, &id, expected_seq, &text, host_id)
                .map_err(|e| e.to_string())?;
            match outcome {
                ox_memory::EditOutcome::Saved(entry) => Ok((entry.id, "updated".into(), None)),
                ox_memory::EditOutcome::Stale => {
                    Err("This memory changed on the host. Refresh before updating.".into())
                }
                ox_memory::EditOutcome::Unavailable => {
                    Err("This memory is no longer available.".into())
                }
            }
        }
        MemoryLifecycleAction::Forget { id } => {
            let entry = store
                .forget_for_project(project_id, &id, host_id)
                .map_err(|e| e.to_string())?;
            Ok((entry.id, "deleted".into(), None))
        }
    }
}

fn compute_execution_plan(job: &PlanJob) -> ExecutionPlan {
    let runtimes = job.config.installed_runtimes();
    let prepared = job.config.prepare();
    // Only include routes currently available on this host; never silently reinsert
    // `job.scope.route` when the session's historical route is no longer available.
    let local_routes: Vec<Route> = prepared
        .as_ref()
        .into_iter()
        .flat_map(|p| {
            p.routes
                .iter()
                .filter(|r| runtimes.contains(&r.runtime) && (!r.is_api() || p.has_api_provider()))
                .cloned()
        })
        .collect();

    let local_host_name = job
        .host_info
        .name
        .as_deref()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or("this computer");

    let usage = job.host_info.subscription_usage.clone().or_else(|| {
        (!job.host_info.subscription_limits.is_empty())
            .then(|| ox_desk_core::usage::overview::from_limits(&job.host_info.subscription_limits))
    });

    // Gather paired peer hosts via `worker-links.json` inventory when links exist.
    let registry = job.host_dir.join("worker-links.json");
    let mut peer_hosts = Vec::new();
    if registry.is_file() {
        let local_val = json!({
            "host": job.host_info,
            "parent_host": true,
            "status": "online",
            "runtimes": runtimes,
            "routes": local_routes,
            "codex_subscription_workers": true,
            "routes_known": prepared.is_ok(),
            "has_project": true,
        });
        if let Ok(inv) =
            ox_host_web::inventory::list(&registry, &job.scope.project, &job.host_id, local_val)
            && let Some(rows) = inv["hosts"].as_array()
        {
            peer_hosts = parse_planner_peer_candidates(rows);
        }
    }

    let store = MemoryStore::open(ox_memory::store_path_for(&job.host_dir));
    let project_id = ox_memory::canonical_project_id(&job.scope.project);
    let freshness_label = job
        .host_info
        .name
        .as_deref()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or(&job.host_id);
    let mut freshness =
        ox_memory::FreshnessContext::for_local_host(freshness_label, std::iter::empty());
    if !freshness_label.eq_ignore_ascii_case(&job.host_id) {
        freshness.known_host_capabilities.insert(
            job.host_id.to_ascii_lowercase(),
            freshness.current_capabilities.clone(),
        );
    }
    let routing_policies: Vec<_> = store
        .list_for_project_id(&project_id, &job.host_id, Sensitivity::LocalOnly)
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e.kind == Kind::RoutingPolicy)
        .map(|e| e.with_evaluated_freshness(&freshness))
        .collect();

    let allow_local_only = std::env::var("OX_MEMORY_ALLOW_LOCAL_ONLY")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
    let sensitivity_cap = std::env::var("OX_MEMORY_MAX_SENSITIVITY")
        .ok()
        .and_then(|v| Sensitivity::parse(&v).ok());
    // If settings snapshot preparation failed, `local_routes` is empty and no unverified
    // route is ever classified as a local private endpoint.
    let local_api_aliases = prepared
        .as_ref()
        .map(|prep| {
            prep.provider_endpoints
                .verified_local_aliases(&local_routes)
        })
        .unwrap_or_default();

    build_execution_plan(&PlannerInputs {
        current_route: job.scope.route.clone(),
        current_model: job.current_model.clone(),
        has_existing_session: job.has_existing_session,
        draft_hint: &job.draft_hint,
        local_host_id: &job.host_id,
        local_host_name,
        local_routes: &local_routes,
        local_resources: job.host_info.resources.as_ref(),
        subscription_usage: usage.as_ref(),
        peer_hosts: &peer_hosts,
        routing_policies: &routing_policies,
        allow_local_only,
        sensitivity_cap,
        local_api_aliases: &local_api_aliases,
        now_secs: now_secs(),
    })
}

fn parse_planner_peer_candidates(rows: &[Value]) -> Vec<PlannerHostCandidate> {
    let mut peer_hosts = Vec::new();
    for row in rows {
        if row["parent_host"] == true {
            continue;
        }
        let h = &row["host"];
        let id = h["id"].as_str().unwrap_or_default().to_owned();
        if id.is_empty() {
            continue;
        }
        let name = row["paired_name"]
            .as_str()
            .or_else(|| h["name"].as_str())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(&id)
            .to_owned();
        let paused = !row["pause"].is_null();
        let online = row["status"] == "online" && !paused;
        let routes_known = row["routes_known"].as_bool().unwrap_or(false);
        let routes: Vec<Route> = serde_json::from_value(row["routes"].clone()).unwrap_or_default();
        let resources: Option<wire::HostResources> =
            serde_json::from_value(h["resources"].clone()).ok();
        let labels: Vec<String> = serde_json::from_value(h["labels"].clone()).unwrap_or_default();
        let may_launch = row["grant"]["may_launch"].as_bool().unwrap_or(false);
        let peer_supports_moves = row["supports_session_moves"].as_bool().unwrap_or(false);
        let may_accept_moves = row["grant"]["may_accept_moves"].as_bool().unwrap_or(false);
        let supports_move = online && peer_supports_moves && may_accept_moves;
        let by_name_only = row["host_use"]["by_name"].as_bool().unwrap_or(false);
        peer_hosts.push(PlannerHostCandidate {
            id,
            name,
            is_local: false,
            online,
            has_project: row["has_project"] == true,
            may_launch,
            supports_move,
            routes_known,
            by_name_only,
            allow_local_only: false,
            routes,
            resources,
            labels,
        });
    }
    peer_hosts
}

/// Structured TOML provider endpoint classifier exercised in isolated unit tests.
#[cfg(test)]
fn classifier_from_codex_home(
    codex_home: Option<&Path>,
) -> ox_desk_core::planner::ProviderEndpointClassifier {
    let mut classifier = ox_desk_core::planner::ProviderEndpointClassifier::default();
    let Some(home) = codex_home else {
        return classifier;
    };
    if let Ok(raw) = std::fs::read_to_string(home.join("codeox.toml"))
        && let Ok(doc) = raw.parse::<toml_edit::DocumentMut>()
        && let Some(providers) = doc
            .get("providers")
            .and_then(toml_edit::Item::as_table_like)
    {
        for (provider_id, item) in providers.iter() {
            let Some(table) = item.as_table_like() else {
                continue;
            };
            let base_url = table
                .get("base_url")
                .and_then(toml_edit::Item::as_str)
                .unwrap_or("");
            classifier.record_provider(provider_id, base_url);
            if let Some(models) = table.get("models").and_then(toml_edit::Item::as_table_like) {
                for (model_key, m_item) in models.iter() {
                    let Some(m_table) = m_item.as_table_like() else {
                        continue;
                    };
                    let model_id = m_table
                        .get("id")
                        .and_then(toml_edit::Item::as_str)
                        .unwrap_or(model_key);
                    let alias = m_table.get("alias").and_then(toml_edit::Item::as_str);
                    classifier.record_model(provider_id, Some(model_id), alias);
                }
            }
        }
    }
    if let Ok(raw) = std::fs::read_to_string(home.join("config.toml"))
        && let Ok(doc) = raw.parse::<toml_edit::DocumentMut>()
        && let Some(selected) = doc.get("model_provider").and_then(toml_edit::Item::as_str)
        && let Some(base_url) = doc
            .get("model_providers")
            .and_then(|p| p.get(selected))
            .and_then(toml_edit::Item::as_table_like)
            .and_then(|t| t.get("base_url"))
            .and_then(toml_edit::Item::as_str)
    {
        classifier.set_legacy_base_url(base_url);
    }
    classifier
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_memory::{NewMemory, Scope as MemScope};

    #[test]
    fn memory_lifecycle_actions_reverify_keep_update_and_forget_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let store = MemoryStore::open(root.join("memory.json"));
        let created = store
            .upsert_with_provenance(
                NewMemory {
                    id: None,
                    scope: MemScope::Project("github.com/oxstack/ox".into()),
                    kind: Kind::Fact,
                    sensitivity: Sensitivity::Private,
                    text: "Use ios-simulator for UI checks.".into(),
                    tags: vec![],
                    pin: true,
                    source_host: "linux-host".into(),
                },
                ox_memory::MemoryProvenance {
                    source_run: Some("turn-1".into()),
                    verified_at: Some(1_700_000_000),
                    verified_host: Some("mac-host".into()),
                    applies_to_capability: Some("ios-simulator".into()),
                },
            )
            .unwrap()
            .entry()
            .clone();

        let linux_caps = BTreeSet::from(["linux".to_string(), "docker".to_string()]);
        let (_, status, reason) = apply_memory_lifecycle(
            &store,
            "github.com/oxstack/ox",
            "linux-host-id",
            "linux-host",
            &linux_caps,
            1_800_000_000,
            MemoryLifecycleAction::Reverify {
                id: created.id.clone(),
            },
        )
        .unwrap();
        assert_eq!(status, "still_stale");
        assert!(reason.unwrap().contains("ios-simulator"));

        // Keep clears stale
        let (_, status, _) = apply_memory_lifecycle(
            &store,
            "github.com/oxstack/ox",
            "linux-host-id",
            "linux-host",
            &linux_caps,
            1_800_000_010,
            MemoryLifecycleAction::Keep {
                id: created.id.clone(),
            },
        )
        .unwrap();
        assert_eq!(status, "kept");

        // Update edits text and clears stale
        let latest = store
            .list(None, None, Sensitivity::LocalOnly)
            .unwrap()
            .into_iter()
            .find(|e| e.id == created.id)
            .unwrap();
        let (_, status, _) = apply_memory_lifecycle(
            &store,
            "github.com/oxstack/ox",
            "linux-host-id",
            "linux-host",
            &linux_caps,
            1_800_000_020,
            MemoryLifecycleAction::Update {
                id: created.id.clone(),
                expected_seq: latest.seq,
                text: "Use headless Sway on Linux for desktop UI checks.".into(),
            },
        )
        .unwrap();
        assert_eq!(status, "updated");

        // Forget deletes
        let (_, status, _) = apply_memory_lifecycle(
            &store,
            "github.com/oxstack/ox",
            "linux-host-id",
            "linux-host",
            &linux_caps,
            1_800_000_030,
            MemoryLifecycleAction::Forget { id: created.id },
        )
        .unwrap();
        assert_eq!(status, "deleted");
        assert!(
            store
                .list(None, None, Sensitivity::LocalOnly)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn memory_lifecycle_mutations_succeed_on_host_scoped_memories_when_display_name_differs_from_uuid()
     {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let store = MemoryStore::open(root.join("memory.json"));
        let host_id = "550e8400-e29b-41d4-a716-446655440000";
        let host_display_name = "Mac Studio";
        assert_ne!(host_id, host_display_name);

        let created = store
            .upsert_with_provenance(
                NewMemory {
                    id: None,
                    scope: MemScope::Host(host_id.into()),
                    kind: Kind::Fact,
                    sensitivity: Sensitivity::Private,
                    text: "Use local nvme scratch volume on this host.".into(),
                    tags: vec![],
                    pin: true,
                    source_host: host_id.into(),
                },
                ox_memory::MemoryProvenance {
                    source_run: Some("turn-host-1".into()),
                    verified_at: Some(1_700_000_000),
                    verified_host: Some(host_id.into()),
                    applies_to_capability: Some("docker".into()),
                },
            )
            .unwrap()
            .entry()
            .clone();

        let stale = store
            .mark_stale(
                &created.id,
                "Scratch path moved during OS upgrade.",
                1_750_000_000,
                host_id,
            )
            .unwrap();
        assert!(stale.stale_reason.is_some());

        // 1. Update on stale host-scoped memory succeeds using stable `host_id` (UUID)
        //    even though `host_display_name` is `"Mac Studio"`.
        let (_, status, _) = apply_memory_lifecycle(
            &store,
            "github.com/oxstack/ox",
            host_id,
            host_display_name,
            &BTreeSet::from(["macos".to_string(), "docker".to_string()]),
            1_800_000_000,
            MemoryLifecycleAction::Update {
                id: created.id.clone(),
                expected_seq: stale.seq,
                text: "Use /Volumes/FastNVMe/scratch on this host.".into(),
            },
        )
        .expect("Update on host-scoped memory must succeed when display name differs from UUID");
        assert_eq!(status, "updated");

        let after_update = store
            .list_for_project_id("github.com/oxstack/ox", host_id, Sensitivity::LocalOnly)
            .unwrap();
        assert_eq!(after_update.len(), 1);
        assert_eq!(
            after_update[0].text,
            "Use /Volumes/FastNVMe/scratch on this host."
        );
        assert_eq!(after_update[0].stale_reason, None);

        // 2. Reverify when capability is missing reports friendly `host_display_name` in UI reason,
        //    and when capability is present verifies against `host_id`.
        let (_, status, still_stale_reason) = apply_memory_lifecycle(
            &store,
            "github.com/oxstack/ox",
            host_id,
            host_display_name,
            &BTreeSet::from(["macos".to_string()]),
            1_800_000_010,
            MemoryLifecycleAction::Reverify {
                id: created.id.clone(),
            },
        )
        .unwrap();
        assert_eq!(status, "still_stale");
        assert!(
            still_stale_reason
                .as_deref()
                .unwrap_or_default()
                .contains(host_display_name),
            "expected friendly display name in UI stale reason, got {still_stale_reason:?}"
        );

        let (_, status, reason) = apply_memory_lifecycle(
            &store,
            "github.com/oxstack/ox",
            host_id,
            host_display_name,
            &BTreeSet::from(["macos".to_string(), "docker".to_string()]),
            1_800_000_020,
            MemoryLifecycleAction::Reverify {
                id: created.id.clone(),
            },
        )
        .unwrap();
        assert_eq!(status, "verified");
        assert_eq!(reason, None);

        // 3. Forget succeeds on the host-scoped memory too.
        let (_, status, _) = apply_memory_lifecycle(
            &store,
            "github.com/oxstack/ox",
            host_id,
            host_display_name,
            &BTreeSet::from(["macos".to_string(), "docker".to_string()]),
            1_800_000_030,
            MemoryLifecycleAction::Forget { id: created.id },
        )
        .unwrap();
        assert_eq!(status, "deleted");
        assert!(
            store
                .list_for_project_id("github.com/oxstack/ox", host_id, Sensitivity::LocalOnly)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn toml_provider_classifier_verifies_resolved_endpoints_not_provider_prefixes() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("codeox.toml"),
            r#"
[providers.ollama]
base_url = "https://api.example.com/v1"
wire_api = "chat_completions"
env_key = "CLOUD_KEY"

[providers.local_box]
base_url = "http://127.0.0.1:11434/v1"
wire_api = "chat_completions"
env_key = "LOCAL_KEY"

[providers.local_box.models.qwen]
id = "qwen2.5-coder:32b"
alias = "private-qwen"
"#,
        )
        .unwrap();

        let classifier = classifier_from_codex_home(Some(tmp.path()));
        let routes = vec![
            Route::codex_api("ollama/foo".into()),
            Route::codex_api("local_box/deepseek".into()),
            Route::codex_api("private-qwen".into()),
        ];
        let verified = classifier.verified_local_aliases(&routes);
        assert!(
            !verified.contains("ollama/foo"),
            "ollama/foo pointed at https://api.example.com must NOT be classified local"
        );
        assert!(verified.contains("local_box/deepseek"));
        assert!(verified.contains("private-qwen"));
    }

    #[test]
    fn planner_inventory_parser_enforces_verified_move_routes_for_existing_sessions_only() {
        let api_route = Route::codex_api("openai/gpt-5-mini".into());
        let rows = vec![
            json!({
                "host": {"id": "peer-api", "name": "API Box"},
                "status": "online",
                "has_project": true,
                "supports_session_moves": true,
                "routes_known": true,
                "routes": [api_route],
                "grant": {"may_launch": true, "may_accept_moves": true},
            }),
            json!({
                "host": {"id": "peer-unverified", "name": "Unverified Sub Box"},
                "status": "online",
                "has_project": true,
                "supports_session_moves": true,
                "routes_known": false,
                "routes": [Route::CODEX_SUBSCRIPTION],
                "grant": {"may_launch": true, "may_accept_moves": true},
            }),
            json!({
                "host": {"id": "peer-sub", "name": "Verified Sub Box"},
                "status": "online",
                "has_project": true,
                "supports_session_moves": true,
                "routes_known": true,
                "routes": [Route::CODEX_SUBSCRIPTION],
                "grant": {"may_launch": true, "may_accept_moves": true},
            }),
        ];
        let candidates = parse_planner_peer_candidates(&rows);
        assert_eq!(candidates.len(), 3);

        // Existing Codex subscription session skips `peer-api` (wrong route) and `peer-unverified`
        // (`routes_known == false`) and selects `peer-sub` on `Route::CODEX_SUBSCRIPTION`.
        let existing_plan = build_execution_plan(&PlannerInputs {
            current_route: Route::CODEX_SUBSCRIPTION,
            current_model: None,
            has_existing_session: true,
            draft_hint: "",
            local_host_id: "local-id",
            local_host_name: "laptop",
            local_routes: &[Route::CODEX_SUBSCRIPTION],
            local_resources: None,
            subscription_usage: None,
            peer_hosts: &candidates,
            routing_policies: &[],
            allow_local_only: false,
            sensitivity_cap: None,
            local_api_aliases: &BTreeSet::new(),
            now_secs: 1_800_000_000,
        });
        let fleet = existing_plan
            .options
            .iter()
            .find(|o| o.preset == ox_desk_core::planner::PlanPreset::ParallelFleet)
            .unwrap();
        assert!(fleet.remote_host);
        assert_eq!(fleet.host_id.as_deref(), Some("peer-sub"));
        assert_eq!(fleet.route, Route::CODEX_SUBSCRIPTION);

        // Brand-new draft (`has_existing_session: false`) with only `peer-api` still recommends `peer-api`.
        let draft_plan = build_execution_plan(&PlannerInputs {
            current_route: Route::CODEX_SUBSCRIPTION,
            current_model: None,
            has_existing_session: false,
            draft_hint: "",
            local_host_id: "local-id",
            local_host_name: "laptop",
            local_routes: &[Route::CODEX_SUBSCRIPTION],
            local_resources: None,
            subscription_usage: None,
            peer_hosts: &candidates[..1],
            routing_policies: &[],
            allow_local_only: false,
            sensitivity_cap: None,
            local_api_aliases: &BTreeSet::new(),
            now_secs: 1_800_000_000,
        });
        let draft_fleet = draft_plan
            .options
            .iter()
            .find(|o| o.preset == ox_desk_core::planner::PlanPreset::ParallelFleet)
            .unwrap();
        assert!(draft_fleet.remote_host);
        assert_eq!(draft_fleet.host_id.as_deref(), Some("peer-api"));
        assert_eq!(draft_fleet.route, api_route);
    }
}
