//! A run owns one immutable Git base and delegates execution to normal worker jobs.
use super::*;
use crate::worktrees::{GitDiffPolicy, WorkerDiffSource, checkpoints::checkout};
use ox_desk_core::{
    fleet::*, memory::route_sensitivity_ceiling, modes::ModeRequest, runtime::Billing,
    side_chat::ReviewResult,
};
use review_guide::{read_records, update};

pub(crate) const FILE: &str = "fleet-runs-v1.json";
pub(crate) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
pub(super) struct Fleet {
    runs: BTreeMap<String, FleetRun>,
    next: Instant,
}
impl Fleet {
    pub(super) fn record(&mut self, run: FleetRun) {
        self.runs.insert(run.id.clone(), run);
        self.trim();
    }
    fn trim(&mut self) {
        let cap = ox_desk_core::review_guide::limit("OX_FLEET_RUNS_MAX", 64);
        while self.runs.len() > cap {
            let Some(key) = self
                .runs
                .values()
                .filter(|r| !r.status.active())
                .min_by_key(|r| r.updated_at)
                .map(|r| r.id.clone())
            else {
                break;
            };
            self.runs.remove(&key);
        }
    }
    pub(super) fn deadline(&self) -> Option<Instant> {
        (self.active() > 0).then_some(self.next)
    }
    pub(super) fn active(&self) -> usize {
        self.runs.values().filter(|r| r.status.active()).count()
    }
    pub(super) fn open(dir: &Path) -> io::Result<Self> {
        let mut runs = BTreeMap::new();
        let mut retired = Vec::new();
        for (key, value) in read_records(&dir.join(FILE))? {
            let mut run = match serde_json::from_value::<FleetRun>(value["run"].clone()) {
                Ok(r) if r.id == key => r,
                _ => {
                    ox_host_service::errlog::record(&format!(
                        "Skipping unreadable Fleet record {key}"
                    ));
                    continue;
                }
            };
            if run.status.active() {
                for n in run.nodes.iter_mut().filter(|n| n.status.active()) {
                    n.status = FleetStatus::Failed;
                    n.error = Some(
                        "Host restarted. Worker outcome unknown. Inspect before retrying.".into(),
                    );
                }
                run.status = FleetStatus::Failed;
                run.updated_at = now().max(run.updated_at.saturating_add(1));
                retired.push(key.clone());
            }
            runs.insert(key, run);
        }
        if !retired.is_empty()
            || runs.len() > ox_desk_core::review_guide::limit("OX_FLEET_RUNS_MAX", 64)
        {
            update(&dir.join(FILE), |rows| {
                for key in retired {
                    if let Some(row) = rows.get_mut(&key)
                        && row["updated"].as_u64().unwrap_or_default() <= runs[&key].updated_at
                    {
                        write_row(row, &runs[&key]);
                    }
                }
            })?;
        }
        let mut fleet = Self {
            runs,
            next: Instant::now(),
        };
        fleet.trim();
        Ok(fleet)
    }
}
pub(super) fn retire_refs(run: &FleetRun, policy: &GitDiffPolicy) {
    if uuid::Uuid::parse_str(&run.id).is_err() {
        return;
    }
    if let Err(e) = checkout(&run.parent_scope.project, policy, |git| {
        git.verify_root()?;
        let prefix = format!("refs/ox/fleet/{}/", run.id);
        for reference in git
            .git(&["for-each-ref", "--format=%(refname)", &prefix])?
            .lines()
            .filter(|r| r.starts_with(&prefix))
        {
            git.git(&["update-ref", "-d", reference])?;
        }
        Ok(())
    }) {
        ox_host_service::errlog::record(&format!("Fleet ref cleanup: {e}"));
    }
}
fn write_row(row: &mut Value, run: &FleetRun) {
    row["updated"] = run.updated_at.into();
    row["active"] = run.status.active().into();
    row["run"] = json!(run);
}
fn persist(dir: &Path, run: &mut FleetRun) -> io::Result<()> {
    run.updated_at = now().max(run.updated_at.saturating_add(1));
    update(&dir.join(FILE), |rows| {
        let row = rows.entry(run.id.clone()).or_insert_with(|| json!({}));
        write_row(row, run);
    })
}
pub(super) fn fingerprint(root: &Path, policy: &GitDiffPolicy) -> io::Result<String> {
    checkout(root, policy, |git| {
        let snap = git.snapshot()?;
        git.git(&["rev-parse", &format!("{}^{{tree}}", snap.oid)])
    })
}
fn snapshot(scope: &Scope, id: &str, policy: &GitDiffPolicy) -> io::Result<(String, String)> {
    checkout(&scope.project, policy, |git| {
        let oid = git.snapshot()?.oid;
        let reference = format!("refs/ox/fleet/{id}/base");
        let tree = git.git(&["rev-parse", &format!("{oid}^{{tree}}")])?;
        git.git(&["update-ref", &reference, &oid, ""])?;
        Ok((tree, reference))
    })
}
fn fork(root: &Path, base: &str, policy: &GitDiffPolicy) -> io::Result<PathBuf> {
    checkout(root, policy, |git| {
        git.verify_root()?;
        let dir = root.join(ox_worktree::DIR);
        std::fs::create_dir_all(&dir)?;
        if dir.canonicalize()? != dir {
            return Err(io::Error::other("Invalid worktree directory"));
        }
        let path = dir.join(format!("fleet-{}", uuid::Uuid::new_v4()));
        let name = path
            .to_str()
            .ok_or_else(|| io::Error::other("Invalid worktree path"))?;
        if let Err(error) = git.git(&["worktree", "add", "--detach", name, base]) {
            let _ = git.git(&["worktree", "remove", "--", name]);
            return Err(error);
        }
        Ok(path)
    })
}
fn stats(
    root: &Path,
    base: &str,
    target: &str,
    policy: &GitDiffPolicy,
) -> io::Result<FleetDiffStats> {
    checkout(root, policy, |git| {
        let mut files = vec![];
        let (mut insertions, mut deletions) = (0, 0);
        let out = git.git(&[
            "diff",
            "--no-renames",
            "--numstat",
            "-z",
            base,
            target,
            "--",
        ])?;
        for line in out.split_terminator('\0') {
            let mut parts = line.splitn(3, '\t');
            insertions += parts
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or_default();
            deletions += parts
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or_default();
            let file = parts
                .next()
                .ok_or_else(|| io::Error::other("Invalid Git diff"))?;
            files.push(file.to_owned())
        }
        Ok(FleetDiffStats {
            files_changed: files.len(),
            files,
            insertions,
            deletions,
        })
    })
}
pub(super) fn worker(owner: &str, prompt: &str, t: &FleetTarget) -> io::Result<WorkerStart> {
    let level = Level::of(t.route.runtime, t.access)
        .ok_or_else(|| io::Error::other("Unsupported worker access"))?;
    let model = match &t.route.billing {
        Billing::Api(alias) => Some(alias.clone()),
        Billing::Subscription => None,
    };
    let start = WorkerStart {
        parent: owner.into(),
        host: None,
        needs: None,
        placement: None,
        checkout: None,
        runtime: t.route.runtime,
        model,
        subscription_model: t.model.clone(),
        mode: WorkerMode::Session,
        task: prompt.into(),
        permission: Some(ModeRequest::Level(level)),
        write: None,
        yolo_confirmed: false,
        max_minutes: None,
    };
    start.validate().map_err(io::Error::other)?;
    Ok(start)
}
impl Engine {
    pub(super) fn board_policy(&self) -> GitDiffPolicy {
        GitDiffPolicy {
            state_dir: self.state_dir.clone(),
            codex_home: self.config.codex_home.clone(),
            allow_outside_workspace: false,
        }
    }
    pub(super) fn board_action(
        &mut self,
        client: u64,
        scope: &Scope,
        owner: &str,
        action: Action,
    ) -> io::Result<ReviewResult> {
        let parent = self
            .running
            .get(scope)
            .map(|l| &l.state)
            .or_else(|| self.cold.get(scope));
        if owner.is_empty()
            || owner.len() > 256
            || !parent.is_some_and(|p| {
                p.sessions.iter().any(|s| s.id == owner) || p.transcripts.contains_key(owner)
            })
        {
            return Err(io::Error::other("Open the parent conversation first"));
        }
        let Action::Fleet(_, op) = action else {
            return self
                .evidence(scope, owner)
                .map(|b| ReviewResult::Evidence(Box::new(b)));
        };
        if op.starts_work() && (self.draining.is_some() || self.update_reserved()) {
            return Err(io::Error::other(crate::handover::REFUSAL));
        }
        let routes = if matches!(*op, FleetAction::Start { .. }) {
            self.config.prepare()?.routes
        } else {
            Default::default()
        };
        if !op.valid(|r| routes.contains(r)) {
            return Err(io::Error::other(
                "Invalid Fleet selection, prompt, model or node count. Check OX_FLEET_MAX_NODES.",
            ));
        }
        let owned = |r: &&FleetRun| r.parent_scope == *scope && r.parent_thread_id == owner;
        match *op {
            FleetAction::List => {}
            FleetAction::Start {
                kind,
                prompt,
                targets,
            } => {
                if !self.running.get(scope).is_some_and(|live| {
                    live.store.catalog_row(owner).is_some()
                        && live.store.transcript(owner).is_some()
                }) {
                    return Err(io::Error::other(
                        "Open the live parent session before starting Fleet",
                    ));
                }
                let caller = Caller::Operator {
                    scope: scope.clone(),
                    parent: owner.into(),
                    device: format!("client-{client}"),
                };
                let starts = targets
                    .iter()
                    .map(|t| {
                        if route_sensitivity_ceiling(&scope.route)
                            > route_sensitivity_ceiling(&t.route)
                            || (t.host != "parent"
                                && route_sensitivity_ceiling(&scope.route)
                                    == ox_memory::Sensitivity::LocalOnly)
                        {
                            return Err(io::Error::other(
                                "Fleet target cannot receive this context",
                            ));
                        }
                        if t.host != "parent"
                            && !ox_host_web::paired_hosts::worker_links(
                                &self.host_dir.join("worker-links.json"),
                            )?
                            .iter()
                            .any(|h| h.id == t.host)
                        {
                            return Err(io::Error::other("Select a paired worker host"));
                        }
                        worker(owner, &prompt, t)
                    })
                    .collect::<io::Result<Vec<_>>>()?;
                let policy = self.board_policy();
                let id = uuid::Uuid::new_v4().to_string();
                let (snapshot_fingerprint, base_checkpoint_ref) = snapshot(scope, &id, &policy)?;
                let mut run = FleetRun {
                    extra: Default::default(),
                    id,
                    kind,
                    parent_scope: scope.clone(),
                    parent_thread_id: owner.into(),
                    prompt,
                    snapshot_fingerprint,
                    base_checkpoint_ref,
                    nodes: vec![],
                    winner_node_id: None,
                    status: FleetStatus::Running,
                    created_at: now(),
                    updated_at: 0,
                };
                let prepared = (|| -> io::Result<()> {
                    for t in targets {
                        let path = fork(&scope.project, &run.base_checkpoint_ref, &policy)?;
                        self.made_worktrees.insert(path.clone());
                        run.nodes.push(FleetNode {
                            extra: Default::default(),
                            id: uuid::Uuid::new_v4().to_string(),
                            label: t.route.label().to_string(),
                            host: t.host,
                            route: t.route,
                            model: t.model,
                            access: t.access,
                            worker_session_id: None,
                            worktree_path: Some(path),
                            status: FleetStatus::Queued,
                            summary: String::new(),
                            diff_stats: None,
                            evidence_summary: None,
                            review_note: None,
                            elapsed_ms: 0,
                            error: None,
                        })
                    }
                    crate::worktrees::save(&self.state_dir, &self.made_worktrees)?;
                    persist(&self.state_dir, &mut run)
                })();
                if let Err(e) = prepared {
                    for node in &mut run.nodes {
                        self.rollback_candidate(scope, node);
                    }
                    retire_refs(&run, &policy);
                    return Err(e);
                }
                for (node, mut start) in run.nodes.iter_mut().zip(starts) {
                    start.checkout = node.worktree_path.clone();
                    let launch = if node.host == "parent" {
                        self.accept_launch(&caller, start).and_then(|accepted| {
                            let job = match &accepted {
                                Accepted::Launch(_, l) => l.origin.job_id,
                                Accepted::Ask(a) => a.origin.job_id,
                            };
                            self.start_accepted(
                                Ok(accepted),
                                Replier::Channel(std::sync::mpsc::sync_channel(1).0),
                            )
                            .map_err(|e| e.to_string())?;
                            Ok(job)
                        })
                    } else {
                        self.forward_launch(caller.clone(), start, &node.host)
                            .and_then(|v| {
                                v["job_id"]
                                    .as_u64()
                                    .ok_or_else(|| "Missing worker ID".to_owned())
                            })
                    };
                    match launch {
                        Ok(job) => {
                            node.id = job.to_string();
                            node.status = FleetStatus::Running
                        }
                        Err(error) => {
                            node.status = FleetStatus::Failed;
                            self.rollback_candidate(scope, node);
                            node.error = Some(error)
                        }
                    }
                }
                if run.nodes.iter().all(|n| !n.status.active()) {
                    retire_refs(&run, &policy);
                    run.status = FleetStatus::Failed
                }
                let saved = persist(&self.state_dir, &mut run);
                self.fleet.record(run);
                saved?;
            }
            ref change => {
                let (run, node) = match change {
                    FleetAction::Evidence { run, node }
                    | FleetAction::Steer { run, node, .. }
                    | FleetAction::Cancel { run, node }
                    | FleetAction::Apply { run, node, .. } => (run, node),
                    _ => unreachable!(),
                };
                let r = self
                    .fleet
                    .runs
                    .get(run)
                    .filter(owned)
                    .ok_or_else(|| io::Error::other("Unknown Fleet run"))?;
                let n = r
                    .nodes
                    .iter()
                    .find(|n| n.id == *node)
                    .ok_or_else(|| io::Error::other("Unknown Fleet candidate"))?;
                if matches!(change, FleetAction::Evidence { .. }) {
                    if n.host != "parent" {
                        return Err(io::Error::other(
                            "Open the worker on its linked host for evidence",
                        ));
                    }
                    let child = Scope {
                        project: n
                            .worktree_path
                            .clone()
                            .ok_or_else(|| io::Error::other("No candidate checkout"))?,
                        route: n.route.clone(),
                    };
                    let session = n
                        .worker_session_id
                        .as_deref()
                        .ok_or_else(|| io::Error::other("Candidate session unavailable"))?;
                    return self
                        .evidence(&child, session)
                        .map(|b| ReviewResult::Evidence(Box::new(b)));
                }
                let job = node.parse::<u64>().map_err(io::Error::other)?;
                if let FleetAction::Apply { files, .. } = change {
                    if n.status != FleetStatus::Completed {
                        return Err(io::Error::other("Wait for a completed candidate"));
                    }
                    if self.shared_checkout(scope, owner, None) {
                        return Err(io::Error::other(wire::SHARED_CHECKOUT_WARNING));
                    }
                    let path = n
                        .worktree_path
                        .as_ref()
                        .ok_or_else(|| io::Error::other("No candidate checkout"))?;
                    let policy = self.board_policy();
                    let target = format!("refs/ox/fleet/{run}/{node}");
                    let diff = stats(&scope.project, &r.base_checkpoint_ref, &target, &policy)?;
                    if files.iter().any(|p| !diff.files.contains(p))
                        || diff
                            .files
                            .iter()
                            .filter(|p| files.is_empty() || files.contains(p))
                            .any(|p| {
                                !valid_selection(&scope.project, p) || !valid_selection(path, p)
                            })
                    {
                        return Err(io::Error::other("Invalid selection or symlink"));
                    }
                    // Validate the immutable tree too. A worker may have changed its worktree since completion.
                    checkout(&scope.project, &policy, |git| {
                        let paths = if files.is_empty() { &diff.files } else { files };
                        for chunk in paths.chunks(32) {
                            let mut args = vec!["ls-tree", "-z", &target, "--"];
                            args.extend(chunk.iter().map(String::as_str));
                            if git
                                .git(&args)?
                                .split_terminator('\0')
                                .any(|entry| !entry.starts_with("100"))
                            {
                                return Err(io::Error::other(
                                    "Cannot apply a symlink or submodule",
                                ));
                            }
                        }
                        Ok(())
                    })?;
                    self.checkpoints.apply_fleet(r, &target, files, &policy)?;
                    let r = self.fleet.runs.get_mut(run).unwrap();
                    if files.is_empty() {
                        r.winner_node_id = Some(node.clone())
                    }
                    persist(&self.state_dir, r)?;
                } else if n.status.active() {
                    let steer = if let FleetAction::Steer { text, .. } = change {
                        Some(text.clone())
                    } else {
                        None
                    };
                    self.control_candidate(job, n.host != "parent", steer)?;
                }
            }
        }
        let mut runs = self
            .fleet
            .runs
            .values()
            .filter(owned)
            .cloned()
            .collect::<Vec<_>>();
        runs.sort_by_key(|r| std::cmp::Reverse(r.created_at));
        let mut hosts = vec![("parent".to_owned(), "This host".to_owned())];
        hosts.extend(
            ox_host_web::paired_hosts::worker_links(&self.host_dir.join("worker-links.json"))?
                .into_iter()
                .map(|h| (h.id, h.name)),
        );
        Ok(ReviewResult::Fleet(runs, hosts))
    }
    fn rollback_candidate(&mut self, parent: &Scope, node: &mut FleetNode) {
        if let Some(path) = node.worktree_path.as_ref()
            && checkout(&parent.project, &self.board_policy(), |git| {
                git.verify_root()?;
                git.git(&[
                    "worktree",
                    "remove",
                    "--",
                    path.to_str()
                        .ok_or_else(|| io::Error::other("Invalid Fleet path"))?,
                ])
            })
            .is_ok()
        {
            self.made_worktrees.remove(path);
            node.worktree_path = None;
            if let Err(e) = crate::worktrees::save(&self.state_dir, &self.made_worktrees) {
                ox_host_service::errlog::record(&format!("Fleet worktree cleanup: {e}"));
            }
        }
    }
    pub(super) fn control_candidate(
        &mut self,
        job: u64,
        remote: bool,
        steer: Option<String>,
    ) -> io::Result<()> {
        if remote {
            return self.control_fleet_job(job, steer);
        }
        if let Some((child, session, _)) = self.workers.job(job) {
            let child = child.clone();
            if !self.running.contains_key(&child) {
                return Err(io::Error::other("Worker scope is closed"));
            }
            let action = match steer {
                Some(text) => Action::SendText(Some(session.into()), text),
                None => Action::Stop(session.into()),
            };
            let key = format!("worker-control:{}", uuid::Uuid::new_v4());
            self.act(routines::ROUTINE_CLIENT, &key, &child, action, None)?;
            return self.process(&child, vec![], true);
        }
        if steer.is_none() && (self.withdraw(job)?.is_some() || self.abort_launch(job)?.is_some()) {
            return Ok(());
        }
        Err(io::Error::other("Worker is still opening or unavailable"))
    }
    pub(super) fn poll_fleet(&mut self, at: Instant) -> io::Result<()> {
        if self.fleet.deadline().is_none_or(|due| at < due) {
            return Ok(());
        }
        self.fleet.next = at + Duration::from_secs(1);
        let policy = self.board_policy();
        for mut run in self
            .fleet
            .runs
            .values()
            .filter(|r| r.status.active())
            .cloned()
            .collect::<Vec<_>>()
        {
            for node in run.nodes.iter_mut().filter(|n| n.status.active()) {
                node.elapsed_ms = now().saturating_sub(run.created_at);
                let Ok(job) = node.id.parse::<u64>() else {
                    continue;
                };
                let remote = self.ledger.data.forwarded.get(&job);
                let report = if let Some(j) = remote {
                    j.fleet_report()
                } else if let Ok(v) = self.job_status(job) {
                    v
                } else {
                    if let Some(outcome) = self
                        .ledger
                        .data
                        .outcomes
                        .iter()
                        .find(|o| o.origin.job_id == job)
                    {
                        node.status = FleetStatus::Failed;
                        node.error = Some(outcome.message.clone());
                    } else if self.asking.contains_key(&job) {
                        node.status = FleetStatus::WaitingForOperator;
                    } else if !self.job_in_use(job) {
                        node.status = FleetStatus::Failed;
                        node.error = Some("Worker did not open".into())
                    }
                    continue;
                };
                node.worker_session_id = report["session"].as_str().map(str::to_owned);
                node.summary = report["result"]
                    .as_str()
                    .or(report["message"].as_str())
                    .unwrap_or_default()
                    .chars()
                    .take(512)
                    .collect();
                node.error = report["error"].as_str().map(str::to_owned);
                node.status = match report["status"].as_str() {
                    Some("completed") if report["worker_changes_pending"] != true => {
                        FleetStatus::Completed
                    }
                    Some("waiting_for_operator") => FleetStatus::WaitingForOperator,
                    Some("failed" | "declined" | "detached") => FleetStatus::Failed,
                    Some("cancelled" | "interrupted") => FleetStatus::Cancelled,
                    _ => FleetStatus::Running,
                };
                if node.status == FleetStatus::Completed {
                    let result = (|| -> io::Result<FleetDiffStats> {
                        let root = node
                            .worktree_path
                            .as_ref()
                            .ok_or_else(|| io::Error::other("No candidate checkout"))?;
                        if remote.is_none()
                            && let Some(session) = &node.worker_session_id
                            && let Ok(board) = self.evidence(
                                &Scope {
                                    project: root.clone(),
                                    route: node.route.clone(),
                                },
                                session,
                            )
                        {
                            node.evidence_summary = Some(board.summary());
                        }
                        checkout(root, &policy, |git| {
                            let oid = if let Some(j) = remote {
                                match j.diff_target(&run.parent_scope).source {
                                    WorkerDiffSource::Commits { repo, commit, .. } => {
                                        let object = format!("{commit}^{{commit}}");
                                        if git.git(&["cat-file", "-e", &object]).is_err() {
                                            git.git(&[
                                                "fetch",
                                                "--no-tags",
                                                "--no-write-fetch-head",
                                                "--",
                                                repo.to_str().ok_or_else(|| {
                                                    io::Error::other("Invalid result checkout")
                                                })?,
                                                &commit,
                                            ])?;
                                        }
                                        git.git(&["rev-parse", "--verify", &object])?
                                    }
                                    _ if report["worker_changes_error"].is_null() => {
                                        git.git(&["rev-parse", &run.base_checkpoint_ref])?
                                    }
                                    _ => {
                                        return Err(io::Error::other(
                                            "Linked worker changes unavailable",
                                        ));
                                    }
                                }
                            } else {
                                git.snapshot()?.oid
                            };
                            git.git(&[
                                "update-ref",
                                &format!("refs/ox/fleet/{}/{}", run.id, node.id),
                                &oid,
                            ])?;
                            stats(root, &run.base_checkpoint_ref, &oid, &policy)
                        })
                    })();
                    match result {
                        Ok(stats) => node.diff_stats = Some(stats),
                        Err(e) => {
                            node.error = Some(e.to_string());
                            node.status = FleetStatus::Failed
                        }
                    }
                }
            }
            if !run.nodes.iter().any(|n| n.status.active()) {
                run.status = if run.nodes.iter().any(|n| n.status == FleetStatus::Completed) {
                    FleetStatus::Completed
                } else {
                    FleetStatus::Failed
                }
            }
            persist(&self.state_dir, &mut run)?;
            self.fleet.record(run);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    #[test]
    fn dirty_candidates_are_identical_and_apply_uses_a_safety_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let root = dir.join("project");
        fs::create_dir(&root).unwrap();
        let scope = Scope {
            project: root.clone(),
            route: Runtime::Codex.route(None),
        };
        let policy = GitDiffPolicy {
            state_dir: dir.join("state"),
            ..Default::default()
        };
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .current_dir(&root)
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            )
        };
        git(&["init", "-q"]);
        fs::write(root.join("tracked"), "base").unwrap();
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=OX",
            "-c",
            "user.email=ox@example.org",
            "commit",
            "-qm",
            "base",
        ]);
        fs::write(root.join("tracked"), "dirty").unwrap();
        fs::write(root.join("new"), "new").unwrap();
        let (snapshot_fingerprint, base_checkpoint_ref) = snapshot(&scope, "run", &policy).unwrap();
        let mut run = FleetRun {
            extra: Default::default(),
            id: "run".into(),
            kind: FleetKind::ParallelFutures,
            parent_scope: scope,
            parent_thread_id: "lead".into(),
            prompt: "test".into(),
            snapshot_fingerprint,
            base_checkpoint_ref,
            nodes: vec![],
            winner_node_id: None,
            status: FleetStatus::Running,
            created_at: 1,
            updated_at: 1,
        };
        persist(&policy.state_dir, &mut run).unwrap();
        assert_eq!(
            fs::metadata(policy.state_dir.join(FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let file = policy.state_dir.join(FILE);
        update(&file,|rows|{
            rows.insert("future".into(),json!({"run":{"status":"future"}}));
            let r=&mut rows.get_mut("run").unwrap()["run"];
            r["future_field"]=json!(42);
            r["nodes"]=json!([{"id":"1","label":"test","host":"parent","route":run.parent_scope.route,"access":ox_desk_core::runtime::Access::Workspace,"status":"running","elapsed_ms":0,"summary":"","future_node":true}]);
        }).unwrap();
        let fleet = Fleet::open(&policy.state_dir).unwrap();
        assert_eq!(fleet.runs["run"].status, FleetStatus::Failed);
        let saved = read_records(&file).unwrap();
        assert_eq!(saved["future"]["run"]["status"], "future");
        assert_eq!(saved["run"]["run"]["future_field"], 42);
        assert_eq!(saved["run"]["run"]["nodes"][0]["future_node"], true);
        let a = fork(&root, &run.base_checkpoint_ref, &policy).unwrap();
        let b = fork(&root, &run.base_checkpoint_ref, &policy).unwrap();
        for path in [&a, &b, &root] {
            assert_eq!(
                fingerprint(path, &policy).unwrap(),
                run.snapshot_fingerprint
            )
        }
        fs::write(a.join("tracked"), "candidate").unwrap();
        fs::write(a.join("new"), "changed").unwrap();
        let oid = checkout(&a, &policy, |git| Ok(git.snapshot()?.oid)).unwrap();
        assert_eq!(
            stats(&a, &run.base_checkpoint_ref, &oid, &policy)
                .unwrap()
                .files_changed,
            2
        );
        let mut history = crate::worktrees::checkpoints::History::default();
        let index = root.join(".git/index");
        let before = fs::read(&index).unwrap();
        history
            .apply_fleet(&run, &oid, &["tracked".into()], &policy)
            .unwrap();
        assert_eq!(
            fs::read_to_string(root.join("tracked")).unwrap(),
            "candidate"
        );
        assert_eq!(fs::read_to_string(root.join("new")).unwrap(), "new");
        assert_eq!(fs::read(index).unwrap(), before);
        assert_eq!(fs::read_to_string(b.join("tracked")).unwrap(), "dirty");
        assert!(history.apply_fleet(&run, &oid, &[], &policy).is_err());
        symlink(&b, root.join("escape")).unwrap();
        assert!(!valid_selection(&root, "escape/new"));
        symlink(root.join("new"), policy.state_dir.join(evidence::FILE)).unwrap();
        assert!(read_records(&policy.state_dir.join(evidence::FILE)).is_err());
    }
}
