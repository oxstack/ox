use crate::{host_protocol::Scope, runtime::Route};
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Copy)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FleetKind {
    FanOut,
    ParallelFutures,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Copy)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FleetStatus {
    Queued,
    Running,
    WaitingForOperator,
    Completed,
    Failed,
    Cancelled,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FleetRun {
    #[serde(flatten)]
    #[cfg_attr(feature = "schema", schemars(skip))]
    pub extra: std::collections::BTreeMap<String, serde_json::Value>,
    pub id: String,
    pub kind: FleetKind,
    pub parent_scope: Scope,
    pub parent_thread_id: String,
    pub prompt: String,
    pub snapshot_fingerprint: String,
    pub base_checkpoint_ref: String,
    pub nodes: Vec<FleetNode>,
    pub winner_node_id: Option<String>,
    pub status: FleetStatus,
    pub created_at: u64,
    pub updated_at: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FleetNode {
    #[serde(flatten)]
    #[cfg_attr(feature = "schema", schemars(skip))]
    pub extra: std::collections::BTreeMap<String, serde_json::Value>,
    pub id: String,
    pub label: String,
    pub host: String,
    pub route: Route,
    pub model: Option<String>,
    pub access: Access,
    pub worker_session_id: Option<String>,
    pub worktree_path: Option<PathBuf>,
    pub status: FleetStatus,
    pub summary: String,
    pub diff_stats: Option<FleetDiffStats>,
    pub evidence_summary: Option<EvidenceSummary>,
    pub review_note: Option<String>,
    pub elapsed_ms: u64,
    pub error: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FleetTarget {
    pub host: String,
    pub route: Route,
    pub model: Option<String>,
    pub access: Access,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FleetDiffStats {
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
    pub files: Vec<String>,
}
use crate::{
    evidence::EvidenceSummary,
    runtime::Access,
    side_chat::{valid_model, valid_route},
};
use std::path::{Path, PathBuf};
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FleetAction {
    List,
    Evidence {
        run: String,
        node: String,
    },
    Start {
        kind: FleetKind,
        prompt: String,
        targets: Vec<FleetTarget>,
    },
    Cancel {
        run: String,
        node: String,
    },
    Steer {
        run: String,
        node: String,
        text: String,
    },
    Apply {
        run: String,
        node: String,
        files: Vec<String>,
    },
}
impl FleetAction {
    pub fn starts_work(&self) -> bool {
        !matches!(
            self,
            Self::List | Self::Evidence { .. } | Self::Cancel { .. }
        )
    }
    pub fn valid(&self, listed: impl Fn(&Route) -> bool) -> bool {
        let message = |s: &str| !s.trim().is_empty() && s.len() <= 65536 && !s.contains('\0');
        let ids = |r: &str, n: &str| valid_model(r) && valid_model(n);
        match self {
            Self::List => true,
            Self::Start {
                prompt, targets, ..
            } => {
                message(prompt)
                    && targets.len() >= 2
                    && targets.len() <= crate::review_guide::limit("OX_FLEET_MAX_NODES", 8)
                    && targets.iter().all(|t| {
                        t.route.runtime.supports_workers()
                            && valid_model(&t.host)
                            && Access::choices(t.route.runtime).contains(&t.access)
                            && listed(&t.route)
                            && valid_route(&t.route, true)
                            && t.model.as_deref().is_none_or(valid_model)
                    })
            }
            Self::Evidence { run, node } | Self::Cancel { run, node } => ids(run, node),
            Self::Steer { run, node, text } => ids(run, node) && message(text),
            Self::Apply { run, node, files } => {
                ids(run, node)
                    && files.len() <= 4096
                    && files.iter().all(|p| valid_relative_path(p))
            }
        }
    }
}
pub fn valid_relative_path(p: &str) -> bool {
    p.len() <= 4096
        && !p.contains(['\\', ':'])
        && !p.chars().any(char::is_control)
        && p.split('/')
            .all(|part| !matches!(part, "" | "." | "..") && !part.eq_ignore_ascii_case(".git"))
}
pub fn valid_selection(root: &Path, p: &str) -> bool {
    let mut path = root.to_owned();
    valid_relative_path(p)
        && p.split('/').all(|part| {
            path.push(part);
            !path.is_symlink()
        })
}
impl FleetStatus {
    pub fn active(self) -> bool {
        matches!(
            self,
            Self::Queued | Self::Running | Self::WaitingForOperator
        )
    }
}
pub fn compare_nodes(nodes: &[FleetNode]) -> Vec<&FleetNode> {
    let mut order: Vec<_> = nodes.iter().collect();
    order.sort_by_key(|n| (n.status != FleetStatus::Completed, n.elapsed_ms));
    order
}
#[test]
fn selection_is_literal_and_relative() {
    for p in [
        "../a", "/a", "a/../x", "C:\\foo", "a/.git/x", "", "./foo", "a//b",
    ] {
        assert!(!valid_relative_path(p))
    }
    assert!(valid_relative_path("a/file name.rs"));
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Fleet,
    Evidence,
}
#[derive(Default)]
pub struct BoardState {
    pub panel: Option<Panel>,
    pub candidate: Option<(String, String)>,
    pub hosts: Vec<(String, String)>,
    pub runs: Vec<FleetRun>,
    pub targets: Vec<FleetTarget>,
    pub selected: Option<String>,
    pub paths: std::collections::BTreeSet<String>,
    pub run_id: Option<String>,
    pub picking: bool,
    pub evidence: Option<crate::evidence::EvidenceBoard>,
    pub error: Option<String>,
}
impl BoardState {
    pub fn candidate_label(&self) -> Option<String> {
        let (run, node) = self.candidate.as_ref()?;
        let label = self
            .runs
            .iter()
            .find(|r| r.id == *run)
            .and_then(|r| r.nodes.iter().find(|n| n.id == *node))
            .map_or("Candidate", |n| n.label.as_str());
        Some(format!("{label} · #{node}"))
    }
    pub fn toggle(&mut self, t: FleetTarget) {
        if let Some(i) = self.targets.iter().position(|v| *v == t) {
            self.targets.remove(i);
        } else {
            self.targets.push(t)
        }
    }
    pub fn toggle_path(&mut self, path: &str) {
        if !self.paths.remove(path) {
            self.paths.insert(path.into());
        }
    }
    pub fn select(&mut self, id: String) {
        self.selected = Some(id);
        self.paths.clear();
    }
    pub fn run(&self) -> Option<&FleetRun> {
        self.runs
            .iter()
            .find(|r| Some(&r.id) == self.run_id.as_ref())
            .or_else(|| self.runs.first())
    }
    pub fn switch_run(&mut self, id: String) {
        self.run_id = Some(id);
        self.selected = None;
        self.paths.clear();
    }
    pub fn selected_node(&self) -> Option<&FleetNode> {
        let run = self.run()?;
        run.nodes
            .iter()
            .find(|n| Some(&n.id) == self.selected.as_ref())
            .or_else(|| {
                run.nodes
                    .iter()
                    .find(|n| n.status == FleetStatus::Completed)
            })
            .or_else(|| run.nodes.first())
    }
    pub fn choices(&self, routes: Vec<(Route, Option<String>)>) -> Vec<(String, FleetTarget)> {
        let mut choices = vec![];
        for (host, name) in &self.hosts {
            for (route, model) in &routes {
                if !route.runtime.supports_workers() {
                    continue;
                }
                let label = format!(
                    "{} / {} {}",
                    name,
                    route.label(),
                    model.as_deref().unwrap_or("")
                );
                choices.push((
                    label,
                    FleetTarget {
                        host: host.clone(),
                        route: route.clone(),
                        model: model.clone(),
                        access: crate::modes::Level::Write.preset(route.runtime),
                    },
                ))
            }
        }
        choices
    }
}
impl FleetNode {
    pub fn changes(&self) -> String {
        self.diff_stats.as_ref().map_or_else(
            || "Awaiting diff".into(),
            |d| {
                format!(
                    "{} files   +{} / -{}",
                    d.files_changed, d.insertions, d.deletions
                )
            },
        )
    }
    pub fn verification(&self) -> String {
        self.evidence_summary.as_ref().map_or_else(
            || "No facts".into(),
            |e| {
                format!(
                    "{} passed / {} failed / {} stale",
                    e.verified, e.failed, e.stale
                )
            },
        )
    }
}
