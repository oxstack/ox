//! Host-side Portable Development Task builder & destination host capability preflight
//! (`Action::PreflightPortableTask`).

use super::*;
use crate::move_bundle::capture_portable_workspace_snapshot;
use ox_desk_core::{
    handoff::portable_objective_and_excerpt,
    host_protocol::Timeline,
    mentions::QueuedPrompt,
    portable_task::{
        PORTABLE_TASK_SCHEMA_VERSION, PortablePreflightOptions, PortablePreflightRequest,
        PortableTaskBundle, PortableTaskDestination, PortableTaskPreflight, PortableTaskSummary,
        PortableWorkerSummary, evaluate_portable_preflight_with_options, select_portable_memories,
    },
    runtime::Route,
};
use ox_memory::{FreshnessContext, MemoryStore, Sensitivity, canonical_project_id, now_secs};

struct PreflightJob {
    client_id: u64,
    req_id: String,
    scope: Scope,
    request: PortablePreflightRequest,
    title: String,
    timeline: Timeline,
    queued_prompts: Vec<String>,
    queued_prompt_items: Vec<QueuedPrompt>,
    non_transferable_queue_reason: Option<String>,
    workers: Vec<PortableWorkerSummary>,
    verification_summary: Option<String>,
    host_info: wire::HostInfo,
    host_id: String,
    host_dir: PathBuf,
    state_dir: PathBuf,
    config: RuntimeConfig,
}

impl Engine {
    pub(super) fn handle_preflight_portable_task(
        &mut self,
        client_id: u64,
        req_id: String,
        scope: Scope,
        request: PortablePreflightRequest,
    ) -> io::Result<()> {
        if !request.is_valid() {
            return self.reply(
                client_id,
                Server::Error {
                    id: Some(req_id),
                    message: "Invalid portable task preflight request.".into(),
                },
            );
        }
        let thread = request.thread.as_str();
        let (title, timeline, last_result) = if let Some(live) = self.running.get(&scope) {
            let row = live.state.sessions.iter().find(|s| s.id == thread);
            let title = row
                .map(|r| r.title.clone())
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| "Session".into());
            let timeline = live
                .state
                .transcripts
                .get(thread)
                .cloned()
                .unwrap_or_default();
            let last_result = row.and_then(|r| r.last_result());
            (title, timeline, last_result)
        } else if let Some(cold) = self.cold.get(&scope) {
            let row = cold.sessions.iter().find(|s| s.id == thread);
            let title = row
                .map(|r| r.title.clone())
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| "Session".into());
            let timeline = cold.transcripts.get(thread).cloned().unwrap_or_default();
            let last_result = row.and_then(|r| r.last_result());
            (title, timeline, last_result)
        } else {
            ("Session".into(), Timeline::default(), None)
        };

        let non_transferable_queue_reason = self
            .non_transferable_queue_reason(&scope, thread)
            .map(str::to_owned);
        let raw_queue = self
            .ledger
            .restore_queues(&scope)
            .0
            .remove(thread)
            .unwrap_or_default();
        let queued_prompts: Vec<String> = raw_queue
            .iter()
            .map(|q| ox_desk_core::mentions::attributed(&q.text, &q.contexts))
            .collect();
        let queued_prompt_items: Vec<QueuedPrompt> = raw_queue
            .into_iter()
            .filter(|q| q.attachments.is_empty() && q.valid())
            .collect();

        let workers = self.collect_portable_workers(&scope, thread);
        let mut verification_parts = Vec::new();
        if let Some(res) = last_result {
            verification_parts.push(format!("Last turn: {:?}", res.outcome));
        }
        if let Some(pr) = self.pr_watches.get(&scope, thread) {
            verification_parts.push(pr.summary_line());
        }
        let verification_summary =
            (!verification_parts.is_empty()).then(|| verification_parts.join(" · "));

        let job = PreflightJob {
            client_id,
            req_id: req_id.clone(),
            scope,
            request,
            title,
            timeline,
            queued_prompts,
            queued_prompt_items,
            non_transferable_queue_reason,
            workers,
            verification_summary,
            host_info: self.host_info(),
            host_id: self.host_id.to_string(),
            host_dir: self.host_dir.clone(),
            state_dir: self.state_dir.clone(),
            config: self.config.clone(),
        };
        let tx = self.tx.clone();
        let spawn = thread::Builder::new()
            .name("ox-portable-preflight".into())
            .spawn(move || {
                let preflight = compute_portable_preflight(job.request.clone(), &job);
                let frame = Server::PortableTaskPreflight {
                    id: job.req_id,
                    scope: job.scope,
                    preflight: Box::new(preflight),
                };
                let _ = tx.send(Message::Discovered(job.client_id, Box::new(frame)));
            });
        if let Err(error) = spawn {
            return self.reply(
                client_id,
                Server::Error {
                    id: Some(req_id),
                    message: format!("Could not run portable task preflight: {error}"),
                },
            );
        }
        Ok(())
    }

    pub(super) fn collect_portable_workers(
        &self,
        scope: &Scope,
        lead_thread: &str,
    ) -> Vec<PortableWorkerSummary> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for job in self.ledger.data.forwarded.values() {
            if job.origin.parent.scope.as_ref() == Some(scope)
                && job.origin.parent.session.as_deref() == Some(lead_thread)
                && seen.insert(job.origin.job_id)
            {
                let target = job.diff_target(scope);
                out.push(PortableWorkerSummary {
                    job_id: job.origin.job_id,
                    runtime: job.origin.runtime.name().to_owned(),
                    status: target.status,
                    host: Some(job.name.clone()).filter(|s| !s.is_empty()),
                    result_ref: target.reference,
                });
            }
        }
        for (worker_scope, worker_session, entry) in self.workers.jobs() {
            if entry.origin.parent.scope.as_ref() == Some(scope)
                && entry.origin.parent.session.as_deref() == Some(lead_thread)
                && seen.insert(entry.origin.job_id)
            {
                let status = self
                    .running
                    .get(worker_scope)
                    .map(|l| &l.state)
                    .or_else(|| self.cold.get(worker_scope))
                    .and_then(|st| st.sessions.iter().find(|s| s.id == worker_session))
                    .map(|s| s.status.clone())
                    .unwrap_or_else(|| "idle".into());
                out.push(PortableWorkerSummary {
                    job_id: entry.origin.job_id,
                    runtime: entry.origin.runtime.name().to_owned(),
                    status,
                    host: None,
                    result_ref: None,
                });
            }
        }
        out.sort_by_key(|w| w.job_id);
        out
    }
}

fn compute_portable_preflight(
    request: PortablePreflightRequest,
    job: &PreflightJob,
) -> PortableTaskPreflight {
    let target_route = request
        .target_route
        .clone()
        .unwrap_or_else(|| job.scope.route.clone());
    let (objective, handoff_excerpt, total_items, omitted_items) =
        portable_objective_and_excerpt(&job.timeline, &job.title);
    let carried_items = handoff_excerpt.len() as u32;

    let workspace = capture_portable_workspace_snapshot(
        &job.state_dir,
        job.config.codex_home.as_deref(),
        &job.scope,
        Some(&request.thread),
        None,
    );

    let destinations = list_portable_destinations(job, &target_route);
    let chosen_dest_id = request.destination_host.clone().or_else(|| {
        destinations
            .iter()
            .find(|d| d.online && d.unavailable_reason.is_none())
            .or_else(|| destinations.first())
            .map(|d| d.id.clone())
    });
    let chosen_dest = chosen_dest_id
        .as_deref()
        .and_then(|id| destinations.iter().find(|d| d.id == id));

    let mut extra_caps: Vec<String> = job
        .config
        .installed_runtimes()
        .into_iter()
        .map(|rt| rt.executable().to_owned())
        .collect();
    if job
        .host_info
        .resources
        .as_ref()
        .is_some_and(|r| !r.gpus.is_empty())
    {
        extra_caps.push("gpu".into());
    }
    let local_host_label = job
        .host_info
        .name
        .as_deref()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or(&job.host_id);
    let mut freshness = FreshnessContext::for_local_host(local_host_label, extra_caps);
    if !local_host_label.eq_ignore_ascii_case(&job.host_id) {
        freshness.known_host_capabilities.insert(
            job.host_id.to_ascii_lowercase(),
            freshness.current_capabilities.clone(),
        );
    }
    for d in &destinations {
        if !d.capabilities_verified {
            continue;
        }
        let set = d
            .capabilities
            .iter()
            .filter_map(|c| ox_memory::normalize_capability(c))
            .collect::<std::collections::BTreeSet<_>>();
        freshness
            .known_host_capabilities
            .insert(d.id.to_ascii_lowercase(), set.clone());
        if !d.name.trim().is_empty() {
            freshness
                .known_host_capabilities
                .insert(d.name.trim().to_ascii_lowercase(), set);
        }
    }

    let project_id = canonical_project_id(&job.scope.project);
    let raw_memories = MemoryStore::open(ox_memory::store_path_for(&job.host_dir))
        .list_for_project_id(&project_id, &job.host_id, Sensitivity::LocalOnly)
        .unwrap_or_default();
    let (selected_memories, withheld_sensitive_memories, stale_memories, required_caps) =
        select_portable_memories(
            &raw_memories,
            &project_id,
            &job.host_id,
            chosen_dest_id.as_deref(),
            &target_route,
            &freshness,
        );
    let memory_transfer_disabled = chosen_dest.is_some_and(|d| !d.may_sync_memory);
    let (memories, withheld_unshared_memories) = if memory_transfer_disabled {
        let omitted = selected_memories.len();
        (Vec::new(), omitted)
    } else {
        (selected_memories, 0)
    };

    let has_checkpoint_or_patch =
        workspace.checkpoint_ref.is_some() || workspace.patch_excerpt.is_some();
    let (checks, can_continue) = evaluate_portable_preflight_with_options(
        chosen_dest,
        &target_route,
        workspace.dirty_files,
        has_checkpoint_or_patch,
        withheld_sensitive_memories,
        &required_caps,
        &PortablePreflightOptions {
            queued_prompt_count: job.queued_prompts.len(),
            non_transferable_queue_reason: job.non_transferable_queue_reason.clone(),
            unshared_memories_omitted: withheld_unshared_memories,
            check_memory_sharing_grant: chosen_dest.is_some(),
        },
    );

    let active_workers = job
        .workers
        .iter()
        .filter(|w| matches!(w.status.as_str(), "running" | "needs_you" | "waiting"))
        .count();
    let completed_workers = job.workers.len().saturating_sub(active_workers);

    let summary = PortableTaskSummary {
        title: job.title.clone(),
        objective: objective.clone(),
        carried_items,
        total_items,
        context_chip_count: request.context_chips.len(),
        queued_prompt_count: job.queued_prompts.len(),
        dirty_files: workspace.dirty_files,
        additions: workspace.additions,
        deletions: workspace.deletions,
        head_commit: workspace.head_commit.clone(),
        branch: workspace.branch.clone(),
        checkpoint_ref: workspace.checkpoint_ref.clone(),
        active_workers,
        completed_workers,
        verification_summary: job.verification_summary.clone(),
        included_memories: memories.len(),
        withheld_sensitive_memories,
        withheld_unshared_memories,
        memory_transfer_disabled,
    };

    let bundle = request.include_export_bundle.then(|| {
        let source_host_name = job
            .host_info
            .name
            .clone()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| job.host_id.clone());
        Box::new(PortableTaskBundle {
            schema_version: PORTABLE_TASK_SCHEMA_VERSION,
            created_at: now_secs(),
            source_host_id: job.host_id.clone(),
            source_host_name,
            source_session: request.thread.clone(),
            source_route: job.scope.route.clone(),
            title: job.title.clone(),
            objective,
            handoff_excerpt,
            total_items,
            omitted_items,
            context_chips: request.context_chips,
            queued_prompts: job.queued_prompts.clone(),
            queued_prompt_items: job.queued_prompt_items.clone(),
            workspace,
            workers: job.workers.clone(),
            verification_summary: job.verification_summary.clone(),
            memories,
            withheld_sensitive_memories,
            withheld_unshared_memories,
            memory_transfer_disabled,
        })
    });

    PortableTaskPreflight {
        thread: request.thread,
        destination_host: chosen_dest_id,
        summary,
        destinations,
        checks,
        stale_memories,
        can_continue,
        bundle,
    }
}

fn list_portable_destinations(
    job: &PreflightJob,
    target_route: &Route,
) -> Vec<PortableTaskDestination> {
    let registry = job.host_dir.join("worker-links.json");
    if !registry.is_file() {
        return Vec::new();
    }
    let runtimes = job.config.installed_runtimes();
    let local_val = json!({
        "host": job.host_info,
        "parent_host": true,
        "status": "online",
        "runtimes": runtimes,
        "routes": [job.scope.route],
        "codex_subscription_workers": true,
        "routes_known": true,
        "has_project": true,
    });
    let Ok(inv) =
        ox_host_web::inventory::list(&registry, &job.scope.project, &job.host_id, local_val)
    else {
        return Vec::new();
    };
    let Some(rows) = inv["hosts"].as_array() else {
        return Vec::new();
    };
    parse_portable_destinations_from_inventory_rows(rows, target_route)
}

fn parse_portable_destinations_from_inventory_rows(
    rows: &[Value],
    target_route: &Route,
) -> Vec<PortableTaskDestination> {
    let mut out = Vec::new();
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
        let status = row["status"].as_str().unwrap_or("unavailable");
        let paused = !row["pause"].is_null();
        let online = status == "online" && !paused;
        let has_project = row["has_project"] == true;
        let peer_supports_moves = row["supports_session_moves"].as_bool().unwrap_or(false);
        let supports_portable_task = row["supports_portable_task"].as_bool().unwrap_or(false);
        let may_accept_moves = row["grant"]["may_accept_moves"].as_bool().unwrap_or(false);
        let may_sync_memory = row["grant"]["may_sync_memory"].as_bool().unwrap_or(false);
        let routes_known = row["routes_known"].as_bool().unwrap_or(false);
        let routes: Vec<Route> = serde_json::from_value(row["routes"].clone()).unwrap_or_default();
        let supports_move = online
            && peer_supports_moves
            && may_accept_moves
            && target_route.runtime.supports_session_moves();
        let os = h["resources"]["os"].as_str().map(str::to_owned);
        let mut capabilities = Vec::new();
        // Record reported OS, GPUs, runtimes, labels, and probed `capabilities` without
        // ever assuming macOS implies `ios-simulator`.
        if let Some(os_str) = &os {
            capabilities.push(os_str.to_ascii_lowercase());
        }
        if h["resources"]["gpus"]
            .as_array()
            .is_some_and(|g| !g.is_empty())
        {
            capabilities.push("gpu".into());
        }
        if let Some(rts) = row["runtimes"].as_array() {
            for rt in rts {
                if let Some(s) = rt.as_str() {
                    capabilities.push(s.to_ascii_lowercase());
                }
            }
        }
        if let Some(labels) = h["labels"].as_array() {
            for l in labels {
                if let Some(s) = l.as_str() {
                    capabilities.push(s.to_ascii_lowercase());
                }
            }
        }
        let capabilities_verified =
            if let Some(probed) = row.get("capabilities").and_then(Value::as_array) {
                for cap in probed {
                    if let Some(s) = cap.as_str() {
                        let lower = s.to_ascii_lowercase();
                        if !capabilities.contains(&lower) {
                            capabilities.push(lower);
                        }
                    }
                }
                true
            } else {
                false
            };
        let unavailable_reason = if paused {
            Some("Destination host is paused or draining".into())
        } else if !online {
            Some(match status {
                "needs_update" => "Update OX on destination host".into(),
                "access_denied" => "Host link access denied".into(),
                _ => "Offline".into(),
            })
        } else if !target_route.runtime.supports_session_moves() {
            Some(format!(
                "{} does not support live session moves",
                target_route.runtime.name()
            ))
        } else if !peer_supports_moves {
            Some("Destination host does not advertise supports_session_moves".into())
        } else if !may_accept_moves {
            Some("Enable move acceptance grant on destination host".into())
        } else if !routes_known || !routes.contains(target_route) {
            Some(format!(
                "{} is unavailable on destination host",
                target_route.label()
            ))
        } else {
            None
        };
        out.push(PortableTaskDestination {
            id,
            name,
            online,
            supports_move,
            supports_portable_task,
            may_sync_memory,
            has_project,
            os,
            routes,
            routes_known,
            capabilities,
            capabilities_verified,
            unavailable_reason,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::host_protocol::TimelineItem;
    use ox_desk_core::portable_task::evaluate_portable_preflight;
    use ox_memory::{Kind, NewMemory, Scope as MemScope};

    #[test]
    fn compute_portable_preflight_builds_export_bundle_and_withholds_local_only() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let host_dir = root.join("host");
        let project_dir = root.join("project");
        std::fs::create_dir_all(&host_dir).unwrap();
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(project_dir.join("app.rs"), "fn main() {}\n").unwrap();

        let store = MemoryStore::open(ox_memory::store_path_for(&host_dir));
        let proj_id = canonical_project_id(&project_dir);
        store
            .upsert(NewMemory {
                id: None,
                scope: MemScope::Project(proj_id.clone()),
                kind: Kind::Preference,
                sensitivity: Sensitivity::Public,
                text: "Format with cargo fmt.".into(),
                tags: vec![],
                pin: true,
                source_host: "host-a".into(),
            })
            .unwrap();
        store
            .upsert(NewMemory {
                id: None,
                scope: MemScope::Project(proj_id),
                kind: Kind::Fact,
                sensitivity: Sensitivity::LocalOnly,
                text: "LOCAL_SECRET_DO_NOT_EXPORT".into(),
                tags: vec![],
                pin: true,
                source_host: "host-a".into(),
            })
            .unwrap();

        let scope = Scope {
            project: project_dir.clone(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let job = PreflightJob {
            client_id: 1,
            req_id: "req-1".into(),
            scope,
            request: PortablePreflightRequest::default(),
            title: "Ship Wave 4".into(),
            timeline: Timeline {
                items: vec![TimelineItem {
                    id: "u1".into(),
                    turn: "t1".into(),
                    role: "user".into(),
                    text: "Implement Continue elsewhere preflight".into(),
                    revision: 1,
                    detail: Value::Null,
                }],
                detail: Value::Null,
                ..Default::default()
            },
            queued_prompts: vec!["Run Android NDK checks next".into()],
            queued_prompt_items: vec![QueuedPrompt {
                id: "q1".into(),
                text: "Run Android NDK checks next".into(),
                ..Default::default()
            }],
            non_transferable_queue_reason: None,
            workers: vec![],
            verification_summary: Some("Last turn: completed".into()),
            host_info: wire::HostInfo {
                subscription_limits: Default::default(),
                subscription_usage: None,
                mode_policy: None,
                resources: None,
                labels: vec![],
                id: Some("host-a".into()),
                name: Some("Yoga".into()),
                version: "0.1.0".into(),
                epoch: "e1".into(),
            },
            host_id: "host-a".into(),
            host_dir: host_dir.clone(),
            state_dir: host_dir,
            config: RuntimeConfig {
                ox: root.join("ox"),
                path: Default::default(),
                desktop: root.join("desktop"),
                home: None,
                codex_home: None,
                stock_clients: None,
            },
        };
        let req = PortablePreflightRequest {
            thread: "thread-1".into(),
            destination_host: None,
            target_route: None,
            context_chips: vec!["src/main.rs:10-25".into()],
            include_export_bundle: true,
        };
        let pf = compute_portable_preflight(req, &job);
        assert_eq!(pf.summary.context_chip_count, 1);
        assert_eq!(pf.summary.queued_prompt_count, 1);
        assert_eq!(pf.summary.included_memories, 1);
        assert_eq!(pf.summary.withheld_sensitive_memories, 1);
        let bundle = pf.bundle.expect("export bundle present");
        assert!(
            !serde_json::to_string(&bundle)
                .unwrap()
                .contains("LOCAL_SECRET_DO_NOT_EXPORT")
        );
    }

    #[test]
    fn inventory_destination_parser_requires_supports_session_moves_exact_route_and_never_assumes_macos_simulator()
     {
        let rows = vec![
            json!({
                "parent_host": false,
                "status": "online",
                "host": {"id": "mac-no-moves", "name": "Mac No Moves", "resources": {"os": "macos"}},
                "grant": {"may_accept_moves": true},
                "supports_session_moves": false,
                "routes_known": true,
                "routes": [Route::CODEX_SUBSCRIPTION],
                "has_project": true,
            }),
            json!({
                "parent_host": false,
                "status": "online",
                "host": {"id": "mac-wrong-route", "name": "Mac Wrong Route", "resources": {"os": "macos"}},
                "grant": {"may_accept_moves": true},
                "supports_session_moves": true,
                "routes_known": true,
                "routes": [Route::codex_api("openai/gpt-5-mini".into())],
                "has_project": true,
            }),
            json!({
                "parent_host": false,
                "status": "online",
                "host": {"id": "mac-ready", "name": "Mac Ready", "resources": {"os": "macos"}},
                "grant": {"may_accept_moves": true},
                "supports_session_moves": true,
                "routes_known": true,
                "routes": [Route::CODEX_SUBSCRIPTION],
                "has_project": true,
            }),
        ];
        let dests =
            parse_portable_destinations_from_inventory_rows(&rows, &Route::CODEX_SUBSCRIPTION);
        assert_eq!(dests.len(), 3);

        // 1. Missing `supports_session_moves` blocks `supports_move` and `evaluate_portable_preflight`!
        assert!(!dests[0].supports_move);
        assert!(
            !dests[0].capabilities.iter().any(|c| c == "ios-simulator"),
            "macOS must never implicitly add ios-simulator capability"
        );
        assert!(!dests[0].capabilities_verified);
        let (_, ready_0) = evaluate_portable_preflight(
            Some(&dests[0]),
            &Route::CODEX_SUBSCRIPTION,
            0,
            true,
            0,
            &std::collections::BTreeSet::new(),
        );
        assert!(!ready_0);

        // 2. Mismatched billing route blocks readiness cleanly!
        assert!(dests[1].unavailable_reason.is_some());
        let (_, ready_1) = evaluate_portable_preflight(
            Some(&dests[1]),
            &Route::CODEX_SUBSCRIPTION,
            0,
            true,
            0,
            &std::collections::BTreeSet::new(),
        );
        assert!(!ready_1);

        // 3. Full move eligibility (`supports_session_moves == true`, `may_accept_moves == true`,
        //    and exact `Route::CODEX_SUBSCRIPTION`) reports ready!
        assert!(dests[2].supports_move);
        assert!(dests[2].unavailable_reason.is_none());
        let (_, ready_2) = evaluate_portable_preflight(
            Some(&dests[2]),
            &Route::CODEX_SUBSCRIPTION,
            0,
            true,
            0,
            &std::collections::BTreeSet::new(),
        );
        assert!(ready_2);
    }

    #[test]
    fn preflight_respects_may_sync_memory_false_and_capability_aware_queue_transfer() {
        use ox_desk_core::portable_task::PreflightStatus;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let host_dir = root.join("host");
        let project_dir = root.join("project");
        std::fs::create_dir_all(&host_dir).unwrap();
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(project_dir.join("lib.rs"), "pub fn ok() {}\n").unwrap();

        let store = MemoryStore::open(ox_memory::store_path_for(&host_dir));
        let proj_id = canonical_project_id(&project_dir);
        store
            .upsert(NewMemory {
                id: None,
                scope: MemScope::Project(proj_id),
                kind: Kind::Preference,
                sensitivity: Sensitivity::Private,
                text: "Prefer cargo clippy --locked.".into(),
                tags: vec!["rust".into()],
                pin: true,
                source_host: "host-a".into(),
            })
            .unwrap();

        let rows = vec![
            json!({
                "parent_host": false,
                "status": "online",
                "host": {"id": "dest-no-mem", "name": "Studio NoMem", "resources": {"os": "linux"}},
                "grant": {"may_accept_moves": true, "may_sync_memory": false},
                "supports_session_moves": true,
                "supports_portable_task": true,
                "routes_known": true,
                "routes": [Route::CODEX_SUBSCRIPTION],
                "has_project": true,
            }),
            json!({
                "parent_host": false,
                "status": "online",
                "host": {"id": "dest-legacy", "name": "Legacy Box", "resources": {"os": "linux"}},
                "grant": {"may_accept_moves": true, "may_sync_memory": true},
                "supports_session_moves": true,
                "supports_portable_task": false,
                "routes_known": true,
                "routes": [Route::CODEX_SUBSCRIPTION],
                "has_project": true,
            }),
        ];
        let dests =
            parse_portable_destinations_from_inventory_rows(&rows, &Route::CODEX_SUBSCRIPTION);
        assert_eq!(dests.len(), 2);
        assert!(dests[0].supports_portable_task && !dests[0].may_sync_memory);
        assert!(!dests[1].supports_portable_task && dests[1].may_sync_memory);

        // 1. Modern destination with `may_accept_moves = true` and `may_sync_memory = false`
        //    and 1 transferable queued prompt: move IS allowed (`can_continue == true`),
        //    queued prompt is Ready, and memory omission is surfaced as a Warning!
        let (checks_no_mem, can_continue_no_mem) = evaluate_portable_preflight_with_options(
            Some(&dests[0]),
            &Route::CODEX_SUBSCRIPTION,
            0,
            true,
            0,
            &std::collections::BTreeSet::new(),
            &PortablePreflightOptions {
                queued_prompt_count: 1,
                non_transferable_queue_reason: None,
                unshared_memories_omitted: 1,
                check_memory_sharing_grant: true,
            },
        );
        assert!(can_continue_no_mem);
        assert!(checks_no_mem.iter().any(|c| {
            c.kind == "queue"
                && c.status == PreflightStatus::Ready
                && c.label.contains("1 queued follow-up ready to transfer")
        }));
        assert!(checks_no_mem.iter().any(|c| {
            c.kind == "memory"
                && c.status == PreflightStatus::Warning
                && c.label.contains("memory sharing off")
                && c.label.contains("1 shared memory omitted")
        }));

        // 2. Legacy destination (`supports_portable_task == false`) with 1 queued prompt:
        //    preflight blocks until queued follow-ups are sent or cleared!
        let (checks_legacy_q, can_continue_legacy_q) = evaluate_portable_preflight_with_options(
            Some(&dests[1]),
            &Route::CODEX_SUBSCRIPTION,
            0,
            true,
            0,
            &std::collections::BTreeSet::new(),
            &PortablePreflightOptions {
                queued_prompt_count: 1,
                non_transferable_queue_reason: None,
                unshared_memories_omitted: 0,
                check_memory_sharing_grant: true,
            },
        );
        assert!(!can_continue_legacy_q);
        assert!(checks_legacy_q.iter().any(|c| {
            c.kind == "queue"
                && c.status == PreflightStatus::Blocked
                && c.label.contains("unsupported")
        }));
    }
}
