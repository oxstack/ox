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
use std::collections::BTreeSet;

struct PlanJob {
    client_id: u64,
    req_id: String,
    scope: Scope,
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
        op: MemoryLifecycleAction,
    ) -> io::Result<()> {
        if !op.is_valid() {
            return self.reply(
                client_id,
                Server::Error {
                    id: Some(req_id),
                    message: "Invalid memory lifecycle action.".into(),
                },
            );
        }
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
                let frame =
                    match apply_memory_lifecycle(&store, &project_id, &host_name, &caps, now, op) {
                        Ok((entry_id, status, stale_reason)) => Server::MemoryLifecycle {
                            id: req_id,
                            scope,
                            entry_id,
                            status,
                            stale_reason,
                        },
                        Err(message) => Server::Error {
                            id: Some(req_id),
                            message,
                        },
                    };
                let _ = tx.send(Message::Discovered(client_id, Box::new(frame)));
            });
        if let Err(error) = spawn {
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
}

fn apply_memory_lifecycle(
    store: &MemoryStore,
    project_id: &str,
    host_name: &str,
    caps: &BTreeSet<String>,
    now: i64,
    op: MemoryLifecycleAction,
) -> Result<(String, String, Option<String>), String> {
    match op {
        MemoryLifecycleAction::Reverify { id } => {
            match store
                .reverify_for_project(project_id, &id, host_name, Some(caps), now)
                .or_else(|_| store.reverify(&id, host_name, Some(caps), now))
                .map_err(|e| e.to_string())?
            {
                ReverifyOutcome::Verified(entry) => Ok((entry.id, "verified".into(), None)),
                ReverifyOutcome::StillStale { entry, reason } => {
                    Ok((entry.id, "still_stale".into(), Some(reason)))
                }
            }
        }
        MemoryLifecycleAction::Keep { id } => {
            let entry = store
                .keep_fresh_for_project(project_id, &id, host_name)
                .or_else(|_| store.keep_fresh(&id, host_name))
                .map_err(|e| e.to_string())?;
            Ok((entry.id, "kept".into(), None))
        }
        MemoryLifecycleAction::Update {
            id,
            expected_seq,
            text,
        } => {
            let outcome = store
                .edit_for_project(project_id, &id, expected_seq, &text, host_name)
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
                .forget_for_project(project_id, &id, host_name)
                .or_else(|_| store.forget(&id, host_name))
                .map_err(|e| e.to_string())?;
            Ok((entry.id, "deleted".into(), None))
        }
    }
}

fn compute_execution_plan(job: &PlanJob) -> ExecutionPlan {
    let runtimes = job.config.installed_runtimes();
    let prepared = job.config.prepare();
    let mut local_routes: Vec<Route> = prepared
        .as_ref()
        .into_iter()
        .flat_map(|p| {
            p.routes
                .iter()
                .filter(|r| runtimes.contains(&r.runtime) && (!r.is_api() || p.has_api_provider()))
                .cloned()
        })
        .collect();
    if !local_routes.contains(&job.scope.route) {
        local_routes.insert(0, job.scope.route.clone());
    }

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
                let routes: Vec<Route> =
                    serde_json::from_value(row["routes"].clone()).unwrap_or_default();
                let resources: Option<wire::HostResources> =
                    serde_json::from_value(h["resources"].clone()).ok();
                let labels: Vec<String> =
                    serde_json::from_value(h["labels"].clone()).unwrap_or_default();
                let may_launch = row["grant"]["may_launch"].as_bool().unwrap_or(false);
                let by_name_only = row["host_use"]["by_name"].as_bool().unwrap_or(false);
                peer_hosts.push(PlannerHostCandidate {
                    id,
                    name,
                    is_local: false,
                    online: row["status"] == "online",
                    has_project: row["has_project"] == true,
                    may_launch,
                    by_name_only,
                    allow_local_only: false,
                    routes,
                    resources,
                    labels,
                });
            }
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
    let local_api_aliases =
        detect_loopback_aliases(job.config.codex_home.as_deref(), &local_routes);

    build_execution_plan(&PlannerInputs {
        current_route: job.scope.route.clone(),
        current_model: job.current_model.clone(),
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

fn detect_loopback_aliases(codex_home: Option<&Path>, routes: &[Route]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(home) = codex_home else {
        return out;
    };
    let Ok(raw) = std::fs::read_to_string(home.join("codeox.toml")) else {
        return out;
    };
    let mut current_provider: Option<String> = None;
    let mut loopback_providers = BTreeSet::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(sec) = trimmed
            .strip_prefix("[providers.")
            .and_then(|s| s.strip_suffix(']'))
        {
            if !sec.contains('.') {
                current_provider = Some(sec.trim().to_ascii_lowercase());
            }
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim() == "base_url"
            && let Some(prov) = &current_provider
        {
            let url = v.trim().trim_matches('"').to_ascii_lowercase();
            if url.contains("://127.0.0.1")
                || url.contains("://localhost")
                || url.contains("://[::1]")
            {
                loopback_providers.insert(prov.clone());
            }
        }
    }
    for route in routes {
        if let ox_desk_core::runtime::Billing::Api(alias) = &route.billing
            && let Some((prov, _)) = alias.split_once('/')
            && loopback_providers.contains(&prov.to_ascii_lowercase())
        {
            out.insert(alias.clone());
        }
    }
    out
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
}
