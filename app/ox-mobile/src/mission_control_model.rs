//! Pure, host-testable model for Mobile Mission Control (Decision-First Home),
//! Lead & Worker session-family hierarchy, Fleet-Summary Live Activity counts,
//! Turn Review jump state machine, Portable Task readiness, and Execution Planner rules.

use crate::{
    catalog_rows::Sort,
    defined_projects::Status,
    live_sessions::LiveSessions,
    session_tree::{
        self, FoldState, ParentLookup, Role, TreeInput, TreeRollup, attach_saved_ancestors,
        build_tree, classify_session, other_workers_label, parent_lookup, saved_sessions,
        session_parent_id,
    },
};
use ox_desk_core::{
    host_protocol::{Scope, SessionOutcome, SessionView},
    mission_control::{MissionCounts, NeedsYouKind, SessionMissionProjection, SessionWaitingKind},
    planner::{ExecutionPlan, MAX_DRAFT_HINT_BYTES, PlanOption, PlanPreset},
    portable_task::{
        PortableTaskDestination, PortableTaskPreflight, destination_move_block_reason,
    },
    quota_resume::QuotaResumeView,
    runtime::Route,
    store::PortablePreflightState,
};
use std::collections::{HashMap, HashSet};

/// How long a completed session remains surfaced in `Ready for review` on Mission Control.
pub(crate) const READY_REVIEW_WINDOW_SECS: i64 = 12 * 3600;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MissionTarget {
    /// `None` for the currently active host, `Some(pairing)` for another paired host.
    pub(crate) pairing: Option<String>,
    pub(crate) host_name: String,
    pub(crate) scope: Scope,
    pub(crate) thread: String,
}

/// Per-host fold overrides for lead worker disclosures and the `Other workers` group
/// on Mobile Mission Control Home.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MissionFoldState {
    per_host: HashMap<Option<String>, FoldState>,
    other_workers_open: bool,
}

#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
impl MissionFoldState {
    pub(crate) fn fold_for(&self, pairing: &Option<String>) -> FoldState {
        self.per_host.get(pairing).cloned().unwrap_or_default()
    }

    pub(crate) fn toggle_lead(&mut self, target: &MissionTarget, currently_expanded: bool) {
        self.per_host
            .entry(target.pairing.clone())
            .or_default()
            .toggle(
                (target.scope.clone(), target.thread.clone()),
                currently_expanded,
            );
    }

    pub(crate) fn toggle_other_workers(&mut self) {
        self.other_workers_open = !self.other_workers_open;
    }
}

/// One host's live and saved session input into [`build_mission_snapshot_with_hierarchy`].
pub(crate) struct MissionHostSource<'a> {
    pub(crate) pairing: Option<String>,
    pub(crate) host_name: String,
    pub(crate) live: &'a LiveSessions,
    pub(crate) saved_history: &'a [(Scope, SessionView)],
}

/// Activity state of a subordinate worker, subagent, or automated review row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MobileWorkerState {
    NeedsYou(NeedsYouKind),
    Working,
    Ready {
        completed_at: i64,
        diff_label: Option<String>,
        has_screenshots: bool,
    },
    Saved,
}

/// One subordinate worker, native subagent, or automated review row nested under a lead
/// card (or under `Other workers` when its lead is unresolved / on another host).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MobileWorkerRow {
    pub(crate) target: MissionTarget,
    pub(crate) title: String,
    pub(crate) role: Role,
    pub(crate) is_automated_review: bool,
    pub(crate) depth: usize,
    pub(crate) state: MobileWorkerState,
    pub(crate) updated_at: i64,
    pub(crate) parent_label: Option<String>,
}

impl MobileWorkerRow {
    pub(crate) fn role_badge(&self) -> String {
        match (self.role, self.is_automated_review) {
            (Role::Worker { job_id: Some(id) }, true) => format!("REVIEW #{id}"),
            (_, true) => "REVIEW WORKER".into(),
            (Role::Worker { job_id: Some(id) }, false) => format!("WORKER #{id}"),
            (Role::Worker { job_id: None }, false) => "WORKER".into(),
            (Role::Subagent, false) => "SUBAGENT".into(),
            (Role::Lead, false) => "LEAD".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MobileNeedsYouCard {
    pub(crate) target: MissionTarget,
    pub(crate) title: String,
    pub(crate) kind: NeedsYouKind,
    pub(crate) detail: String,
    pub(crate) updated_at: i64,
    pub(crate) role: Role,
    pub(crate) is_automated_review: bool,
    pub(crate) lead_title: Option<String>,
    pub(crate) rollup: TreeRollup,
    pub(crate) expanded: bool,
    pub(crate) workers: Vec<MobileWorkerRow>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MobileReadyCard {
    pub(crate) target: MissionTarget,
    pub(crate) title: String,
    pub(crate) completed_at: i64,
    pub(crate) diff_label: Option<String>,
    pub(crate) has_screenshots: bool,
    pub(crate) is_worker: bool,
    pub(crate) rollup: TreeRollup,
    pub(crate) expanded: bool,
    pub(crate) workers: Vec<MobileWorkerRow>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MobileWorkingCard {
    pub(crate) target: MissionTarget,
    pub(crate) title: String,
    pub(crate) runtime_label: String,
    pub(crate) updated_at: i64,
    pub(crate) is_worker: bool,
    pub(crate) lead_is_live: bool,
    pub(crate) rollup: TreeRollup,
    pub(crate) expanded: bool,
    pub(crate) workers: Vec<MobileWorkerRow>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MissionSnapshot {
    pub(crate) counts: MissionCounts,
    pub(crate) needs_you: Vec<MobileNeedsYouCard>,
    pub(crate) ready: Vec<MobileReadyCard>,
    pub(crate) working: Vec<MobileWorkingCard>,
    pub(crate) other_workers: Vec<MobileWorkerRow>,
    pub(crate) other_workers_waiting: usize,
    pub(crate) other_workers_open: bool,
}

impl MissionSnapshot {
    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn other_workers_header(&self) -> String {
        let chevron = if self.other_workers_open { "v" } else { ">" };
        format!(
            "{chevron} {}",
            other_workers_label(self.other_workers.len(), self.other_workers_waiting)
        )
    }
}

/// ASCII-safe (`>` / `v`) worker branch disclosure label for Mission Control lead cards.
pub(crate) fn ascii_worker_disclosure_label(
    rollup: TreeRollup,
    worker_count: usize,
    expanded: bool,
) -> Option<String> {
    let count = rollup.descendants.max(rollup.children).max(worker_count);
    if count == 0 {
        return None;
    }
    let chevron = if expanded { "v" } else { ">" };
    let noun = if count == 1 { "WORKER" } else { "WORKERS" };
    Some(if rollup.waiting > 0 {
        format!("{chevron} {count} {noun} · {} NEEDS YOU", rollup.waiting)
    } else if rollup.running > 0 {
        format!("{chevron} {count} {noun} · {} LIVE", rollup.running)
    } else {
        format!("{chevron} {count} {noun}")
    })
}

fn display_title(row: &SessionView) -> String {
    let trimmed = row.title.trim();
    if trimmed.is_empty() {
        row.id.clone()
    } else {
        trimmed.to_owned()
    }
}

fn row_in_terminal(row: &SessionView) -> bool {
    row.detail["terminal"] == true || row.detail["in_terminal"] == true
}

fn row_quota_resume(row: &SessionView) -> Option<QuotaResumeView> {
    serde_json::from_value(row.detail["marks"]["quota_resume"].clone()).ok()
}

fn is_automated_review_session(row: &SessionView) -> bool {
    row.detail["guardian_review"] == true
        || row.detail["row"]["threadSource"].as_str() == Some("guardian_review")
        || row.detail["row"]["threadSource"].as_str() == Some("guardianReview")
        || row.detail["thread_source"].as_str() == Some("guardian_review")
        || row.detail["worker_marks"]["mode"].as_str() == Some("review")
        || row.detail["worker_marks"]["review"] == true
}

fn row_diff_and_screenshots(row: &SessionView) -> (Option<String>, bool) {
    let projection = SessionMissionProjection::from_detail(&row.detail);
    let diff_label = projection
        .diff_summary
        .and_then(|summary| summary.format_label());
    (diff_label, projection.has_screenshots)
}

#[derive(Clone, Debug)]
enum ClassifiedState {
    NeedsYou {
        kind: NeedsYouKind,
        detail: String,
    },
    Working,
    Ready {
        completed_at: i64,
        diff_label: Option<String>,
        has_screenshots: bool,
    },
    Idle,
}

#[derive(Clone, Debug)]
struct EvaluatedSession {
    target: MissionTarget,
    title: String,
    role: Role,
    is_automated_review: bool,
    parent: Option<ParentLookup>,
    updated_at: i64,
    from_live: bool,
    state: ClassifiedState,
}

impl EvaluatedSession {
    fn is_waiting(&self) -> bool {
        matches!(self.state, ClassifiedState::NeedsYou { .. })
    }

    fn is_running(&self) -> bool {
        matches!(self.state, ClassifiedState::Working)
    }

    fn is_actionable_or_active(&self) -> bool {
        !matches!(self.state, ClassifiedState::Idle)
    }

    fn to_worker_row(&self, depth: usize, parent_label: Option<String>) -> MobileWorkerRow {
        let state = match &self.state {
            ClassifiedState::NeedsYou { kind, .. } => MobileWorkerState::NeedsYou(*kind),
            ClassifiedState::Working => MobileWorkerState::Working,
            ClassifiedState::Ready {
                completed_at,
                diff_label,
                has_screenshots,
            } => MobileWorkerState::Ready {
                completed_at: *completed_at,
                diff_label: diff_label.clone(),
                has_screenshots: *has_screenshots,
            },
            ClassifiedState::Idle => MobileWorkerState::Saved,
        };
        MobileWorkerRow {
            target: self.target.clone(),
            title: self.title.clone(),
            role: self.role,
            is_automated_review: self.is_automated_review,
            depth,
            state,
            updated_at: self.updated_at,
            parent_label,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn evaluate_session(
    pairing: &Option<String>,
    host_name: &str,
    scope: &Scope,
    row: &SessionView,
    lineage_row: &SessionView,
    waiting: bool,
    from_live: bool,
    now_secs: i64,
) -> EvaluatedSession {
    let status = if from_live {
        crate::defined_projects::session_status(&row.status, waiting)
    } else {
        Status::Idle
    };
    let (role, origin) = classify_session(lineage_row);
    let is_automated_review =
        is_automated_review_session(row) || is_automated_review_session(lineage_row);
    let parent = parent_lookup(scope, origin.as_ref(), session_parent_id(lineage_row));
    let title = display_title(row);
    let target = MissionTarget {
        pairing: pairing.clone(),
        host_name: host_name.to_owned(),
        scope: scope.clone(),
        thread: row.id.clone(),
    };
    let projection = SessionMissionProjection::from_detail(&row.detail);

    let state = if from_live && status == Status::NeedsApproval {
        let kind = match projection.waiting_kind {
            Some(SessionWaitingKind::Question) => NeedsYouKind::Question,
            _ => NeedsYouKind::Approval,
        };
        ClassifiedState::NeedsYou {
            kind,
            detail: format!("{} · {}", host_name, scope.route.label()),
        }
    } else if from_live && let Some(qr) = row_quota_resume(row) {
        ClassifiedState::NeedsYou {
            kind: NeedsYouKind::QuotaReset,
            detail: qr.banner_text(now_secs),
        }
    } else if from_live && row_in_terminal(row) {
        ClassifiedState::NeedsYou {
            kind: NeedsYouKind::BlockedTerminal,
            detail: format!(
                "Active in stock {} terminal on {}",
                scope.route.runtime.name(),
                host_name
            ),
        }
    } else if from_live && status == Status::Live {
        ClassifiedState::Working
    } else if let Some(res) = row.last_result()
        && res.outcome == SessionOutcome::Completed
        && (now_secs <= 0 || now_secs.saturating_sub(res.completed_at) <= READY_REVIEW_WINDOW_SECS)
    {
        let (diff_label, has_screenshots) = row_diff_and_screenshots(row);
        ClassifiedState::Ready {
            completed_at: res.completed_at,
            diff_label,
            has_screenshots,
        }
    } else {
        ClassifiedState::Idle
    };

    EvaluatedSession {
        target,
        title,
        role,
        is_automated_review,
        parent,
        updated_at: row.updated_at,
        from_live,
        state,
    }
}

/// Build an ordered [`MissionSnapshot`] across one or more hosts' [`LiveSessions`].
#[cfg(test)]
pub(crate) fn build_mission_snapshot<'a>(
    hosts: impl IntoIterator<Item = (Option<String>, String, &'a LiveSessions)>,
    now_secs: i64,
) -> MissionSnapshot {
    let sources: Vec<MissionHostSource<'a>> = hosts
        .into_iter()
        .map(|(pairing, host_name, live)| MissionHostSource {
            pairing,
            host_name,
            live,
            saved_history: &[],
        })
        .collect();
    build_mission_snapshot_with_hierarchy(sources, &MissionFoldState::default(), now_secs)
}

/// Build a lead-first [`MissionSnapshot`] preserving OX's shared session-family hierarchy
/// (`classify_session` + `attach_saved_ancestors` + `build_tree`) across live and saved
/// sessions on one or more paired hosts.
pub(crate) fn build_mission_snapshot_with_hierarchy<'a>(
    hosts: impl IntoIterator<Item = MissionHostSource<'a>>,
    folds: &MissionFoldState,
    now_secs: i64,
) -> MissionSnapshot {
    let mut counts = MissionCounts::default();
    let mut needs_you = Vec::new();
    let mut ready = Vec::new();
    let mut working = Vec::new();
    let mut other_workers = Vec::new();
    let mut other_workers_waiting = 0usize;

    for source in hosts {
        let MissionHostSource {
            pairing,
            host_name,
            live,
            saved_history,
        } = source;

        let saved_map = saved_sessions(saved_history);
        let mut inputs: Vec<TreeInput<EvaluatedSession>> = Vec::new();
        let mut seen_keys: HashSet<(Scope, String)> = HashSet::new();

        for (scope, sessions) in &live.sessions {
            for row in sessions.values() {
                if live.archived_id(scope, &row.id) {
                    continue;
                }
                let waiting = live
                    .waiting
                    .get(scope)
                    .is_some_and(|ids| ids.contains(&row.id));
                let lineage_row = saved_map
                    .get(&(scope, row.id.as_str()))
                    .map_or(row, |saved| {
                        session_tree::child_record(scope, Some(row), saved)
                    });
                let eval = evaluate_session(
                    &pairing,
                    &host_name,
                    scope,
                    row,
                    lineage_row,
                    waiting,
                    true,
                    now_secs,
                );
                let key = (scope.clone(), row.id.clone());
                seen_keys.insert(key.clone());
                inputs.push(TreeInput {
                    key,
                    title: eval.title.clone(),
                    role: eval.role,
                    parent: eval.parent.clone(),
                    updated_at: eval.updated_at,
                    running: eval.is_running(),
                    waiting: eval.is_waiting(),
                    matched: eval.is_actionable_or_active(),
                    item: eval,
                });
            }
        }

        // Attach saved ancestors of live workers AND saved children / recently completed
        // saved sessions so lead+worker families survive across live and saved storage!
        let owned_parent_scopes: Vec<Scope> = inputs
            .iter()
            .filter(|node| !node.role.is_subordinate())
            .map(|node| node.key.0.clone())
            .collect();
        let parent_scopes: HashSet<&Scope> = owned_parent_scopes.iter().collect();
        let live_leads: Vec<(Scope, String)> = inputs
            .iter()
            .filter(|node| !node.role.is_subordinate())
            .map(|node| node.key.clone())
            .collect();

        let mut saved_additions: Vec<TreeInput<EvaluatedSession>> = Vec::new();
        for (&(scope, id), &saved_row) in &saved_map {
            let key = (scope.clone(), id.to_owned());
            if seen_keys.contains(&key) || live.archived_id(scope, id) {
                continue;
            }
            let eval = evaluate_session(
                &pairing, &host_name, scope, saved_row, saved_row, false, false, now_secs,
            );
            let is_child_of_live_lead = live_leads.iter().any(|(lead_scope, lead_id)| {
                session_tree::is_host_child_of(
                    scope,
                    saved_row,
                    lead_scope,
                    lead_id,
                    &parent_scopes,
                )
            });
            if eval.is_actionable_or_active() || is_child_of_live_lead {
                seen_keys.insert(key.clone());
                saved_additions.push(TreeInput {
                    key,
                    title: eval.title.clone(),
                    role: eval.role,
                    parent: eval.parent.clone(),
                    updated_at: eval.updated_at,
                    running: false,
                    waiting: false,
                    matched: eval.is_actionable_or_active(),
                    item: eval,
                });
            }
        }
        drop(parent_scopes);
        inputs.extend(saved_additions);

        attach_saved_ancestors(
            &mut inputs,
            saved_history,
            |scope, row| !live.archived_id(scope, &row.id),
            |scope, row| {
                let eval = evaluate_session(
                    &pairing, &host_name, scope, row, row, false, false, now_secs,
                );
                Some(TreeInput {
                    key: (scope.clone(), row.id.clone()),
                    title: eval.title.clone(),
                    role: eval.role,
                    parent: eval.parent.clone(),
                    updated_at: eval.updated_at,
                    running: false,
                    waiting: false,
                    matched: false,
                    item: eval,
                })
            },
        );

        // Count every actionable/active session once across the host.
        for node in &inputs {
            match &node.item.state {
                ClassifiedState::NeedsYou { .. } => counts.needs_you += 1,
                ClassifiedState::Working => counts.working += 1,
                ClassifiedState::Ready { .. } => counts.ready_for_review += 1,
                ClassifiedState::Idle => {}
            }
        }

        if inputs.is_empty() {
            continue;
        }

        // Build full expanded family tree (`AllExpanded`) so we inspect every lead's
        // complete subordinate worker family regardless of whether the user collapsed
        // its disclosure, then apply `host_fold` to control `expanded`.
        let host_fold = folds.fold_for(&pairing);
        let (all_rows, _) = build_tree(inputs, Sort::Recent, true, &FoldState::default());

        // Partition `all_rows` into root families: each depth-0 row owns all immediately
        // following rows with `depth > 0`? Note: `build_tree(..., filtering=true, ...)`
        // always expands every branch! Let's verify: `FoldState::is_expanded(..., filtering=true)`
        // unconditionally returns `true`! So `all_rows` contains every root followed
        // in depth-first urgency order by all of its descendants (`depth >= 1`)!
        let mut idx = 0;
        let mut expanded_waiting_children: HashSet<(Scope, String)> = HashSet::new();
        let mut pending_worker_needs_you: Vec<((Scope, String), MobileNeedsYouCard)> = Vec::new();

        while idx < all_rows.len() {
            let root = &all_rows[idx];
            let mut end = idx + 1;
            while end < all_rows.len() && all_rows[end].depth > 0 {
                end += 1;
            }
            let descendants = &all_rows[idx + 1..end];
            let root_expanded =
                root.rollup.children > 0 && host_fold.is_expanded(&root.key, &root.rollup, false);

            if !root.role.is_subordinate() {
                // Lead family!
                let lead_title = root.item.title.clone();
                let worker_rows: Vec<MobileWorkerRow> = descendants
                    .iter()
                    .map(|child| child.item.to_worker_row(child.depth, None))
                    .collect();

                // Collect any waiting descendants as direct `Needs you` shortcuts
                // (suppressed when the waiting lead itself is expanded in `Needs you`,
                // per `app/ox-mobile/DESIGN.md:137`).
                let lead_is_waiting = root.item.is_waiting();
                if lead_is_waiting && root_expanded {
                    for child in descendants {
                        if child.item.is_waiting() {
                            expanded_waiting_children.insert(child.key.clone());
                        }
                    }
                }
                for child in descendants {
                    if let ClassifiedState::NeedsYou { kind, detail } = &child.item.state {
                        let detail_with_lead = format!("Lead: {lead_title} · {detail}");
                        pending_worker_needs_you.push((
                            child.key.clone(),
                            MobileNeedsYouCard {
                                target: child.item.target.clone(),
                                title: child.item.title.clone(),
                                kind: *kind,
                                detail: detail_with_lead,
                                updated_at: child.item.updated_at,
                                role: child.role,
                                is_automated_review: child.item.is_automated_review,
                                lead_title: Some(lead_title.clone()),
                                rollup: child.rollup,
                                expanded: false,
                                workers: Vec::new(),
                            },
                        ));
                    }
                }

                // Place the lead card into its highest-urgency Mission Control band.
                if let ClassifiedState::NeedsYou { kind, detail } = &root.item.state {
                    needs_you.push(MobileNeedsYouCard {
                        target: root.item.target.clone(),
                        title: lead_title,
                        kind: *kind,
                        detail: detail.clone(),
                        updated_at: root.item.updated_at.max(root.rollup.latest_activity),
                        role: root.role,
                        is_automated_review: root.item.is_automated_review,
                        lead_title: None,
                        rollup: root.rollup,
                        expanded: root_expanded,
                        workers: worker_rows,
                    });
                } else if root.item.is_running() || root.rollup.running > 0 {
                    // DESIGN.md:137: "A running worker makes its lead show LIVE."
                    working.push(MobileWorkingCard {
                        target: root.item.target.clone(),
                        title: lead_title,
                        runtime_label: root.item.target.scope.route.label(),
                        updated_at: root.item.updated_at.max(root.rollup.latest_activity),
                        is_worker: false,
                        lead_is_live: root.item.is_running(),
                        rollup: root.rollup,
                        expanded: root_expanded,
                        workers: worker_rows,
                    });
                } else {
                    // Lead or one of its subordinate workers/automated reviews completed!
                    let lead_ready = match &root.item.state {
                        ClassifiedState::Ready {
                            completed_at,
                            diff_label,
                            has_screenshots,
                        } => Some((*completed_at, diff_label.clone(), *has_screenshots)),
                        _ => None,
                    };
                    let newest_ready_worker = descendants
                        .iter()
                        .filter_map(|child| match &child.item.state {
                            ClassifiedState::Ready {
                                completed_at,
                                diff_label,
                                has_screenshots,
                            } => Some((*completed_at, diff_label.clone(), *has_screenshots)),
                            _ => None,
                        })
                        .max_by_key(|(completed_at, _, _)| *completed_at);

                    if let Some((completed_at, diff_label, has_screenshots)) =
                        lead_ready.or(newest_ready_worker)
                    {
                        ready.push(MobileReadyCard {
                            target: root.item.target.clone(),
                            title: lead_title,
                            completed_at,
                            diff_label,
                            has_screenshots,
                            is_worker: false,
                            rollup: root.rollup,
                            expanded: root_expanded,
                            workers: worker_rows,
                        });
                    }
                }
            } else {
                // Unresolved / parentless / linked-host worker family!
                // Group under `other_workers` (live first, then newest ready/saved),
                // while keeping waiting workers directly reachable in `Needs you`!
                for row in &all_rows[idx..end] {
                    let parent_label = if row.depth == 0 {
                        row.parent_label.clone()
                    } else {
                        Some(format!("Worker: {}", root.item.title))
                    };
                    if let ClassifiedState::NeedsYou { kind, detail } = &row.item.state {
                        let full_detail = match &parent_label {
                            Some(lbl) => format!("{lbl} · {detail}"),
                            None => detail.clone(),
                        };
                        needs_you.push(MobileNeedsYouCard {
                            target: row.item.target.clone(),
                            title: row.item.title.clone(),
                            kind: *kind,
                            detail: full_detail,
                            updated_at: row.item.updated_at,
                            role: row.role,
                            is_automated_review: row.item.is_automated_review,
                            lead_title: parent_label.clone(),
                            rollup: row.rollup,
                            expanded: false,
                            workers: Vec::new(),
                        });
                        other_workers_waiting += 1;
                    }
                    if row.item.is_actionable_or_active() || row.item.from_live {
                        other_workers.push(row.item.to_worker_row(row.depth, parent_label));
                    }
                }
            }

            idx = end;
        }

        for (key, card) in pending_worker_needs_you {
            if !expanded_waiting_children.contains(&key) {
                needs_you.push(card);
            }
        }
    }

    needs_you.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.title.cmp(&b.title))
    });
    ready.sort_by(|a, b| {
        b.completed_at
            .cmp(&a.completed_at)
            .then_with(|| a.title.cmp(&b.title))
    });
    working.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.title.cmp(&b.title))
    });
    // DESIGN.md:138: "reveal families without a local lead, live first and then newest saved activity."
    other_workers.sort_by(|a, b| {
        let rank = |s: &MobileWorkerState| match s {
            MobileWorkerState::NeedsYou(_) => 3u8,
            MobileWorkerState::Working => 2u8,
            MobileWorkerState::Ready { .. } => 1u8,
            MobileWorkerState::Saved => 0u8,
        };
        rank(&b.state)
            .cmp(&rank(&a.state))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.title.cmp(&b.title))
    });

    MissionSnapshot {
        counts,
        needs_you,
        ready,
        working,
        other_workers,
        other_workers_waiting,
        other_workers_open: folds.other_workers_open || other_workers_waiting > 0,
    }
}

/// Pending request to open `Screen::TurnReview` once a local or cross-host
/// conversation finishes opening and loading its transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingTurnReview {
    pub(crate) pairing: Option<String>,
    pub(crate) scope: Scope,
    pub(crate) thread: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnReviewResolution {
    /// Still switching paired hosts, opening catalog scope, or loading transcript.
    Wait,
    /// Target conversation and transcript are open and ready on screen — open Turn Review now.
    OpenReview,
    /// User navigated to a different settled conversation — discard stale intent.
    Cancel,
}

impl PendingTurnReview {
    pub(crate) fn resolve(
        &self,
        current_pairing: Option<&str>,
        current_scope: Option<&Scope>,
        current_owner: Option<&str>,
        navigation_in_flight: bool,
        transcript_ready: bool,
        transcript_loading: bool,
    ) -> TurnReviewResolution {
        let matches_host = match (&self.pairing, current_pairing) {
            (Some(expected), Some(actual)) => expected == actual,
            (None, None) => true,
            (Some(_), None) | (None, Some(_)) => false,
        };
        let matches_target = matches_host
            && current_scope == Some(&self.scope)
            && current_owner == Some(self.thread.as_str());
        if matches_target {
            if transcript_ready && !transcript_loading {
                TurnReviewResolution::OpenReview
            } else {
                TurnReviewResolution::Wait
            }
        } else if navigation_in_flight {
            TurnReviewResolution::Wait
        } else {
            TurnReviewResolution::Cancel
        }
    }
}

/// Actionable follow-up banner when the user selects a remote fleet preset from an
/// unstarted new draft on Mobile (equivalent to Desktop's remote-preset guidance,
/// plus a 1-tap host switch / Hosts navigation action while keeping the draft intact).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MobileRemoteDraftAction {
    pub(crate) target_pairing: Option<String>,
    pub(crate) host_name: String,
    pub(crate) route: Route,
    pub(crate) button_label: String,
    pub(crate) notice: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MobilePlanApplication {
    /// Existing active thread + remote preset: open Portable Task ("Continue elsewhere…").
    OpenPortableTask { host_id: Option<String> },
    /// Unstarted draft + remote preset: preserve draft text, surface actionable status
    /// notice, and offer 1-tap switch to that paired host (or `Open Hosts`).
    RemoteDraft(MobileRemoteDraftAction),
    /// Switch the conversation/draft to a new local route.
    SwitchLocalRoute(Route),
    /// Apply a specific model override on the current route.
    SelectModel(String),
    /// Keep current route and model; close planner cleanly.
    KeepCurrentRoute { notice: String },
}

pub(crate) fn plan_mobile_execution_application(
    option: &PlanOption,
    owner: Option<&str>,
    creating: bool,
    current_route: Option<&Route>,
    matched_pairing: Option<String>,
) -> MobilePlanApplication {
    let has_started_thread = owner.is_some() && !creating;
    if option.remote_host {
        if has_started_thread {
            if current_route.is_some_and(|route| route == &option.route) {
                return MobilePlanApplication::OpenPortableTask {
                    host_id: option.host_id.clone(),
                };
            }
            let active_label = current_route
                .map(Route::label)
                .unwrap_or_else(|| "its current route".into());
            let button_label = if matched_pairing.is_some() {
                format!("Switch to {}", option.host)
            } else {
                "Open Hosts".into()
            };
            let notice = format!(
                "{} on {} uses {}, while this session uses {} and cannot change routes mid-thread. Switch to {} to start a new session on {}, or use Continue elsewhere for a host supporting {}.",
                option.preset.title(),
                option.host,
                option.route.label(),
                active_label,
                option.host,
                option.route.label(),
                active_label,
            );
            return MobilePlanApplication::RemoteDraft(MobileRemoteDraftAction {
                target_pairing: matched_pairing,
                host_name: option.host.clone(),
                route: option.route.clone(),
                button_label,
                notice,
            });
        }
        let button_label = if matched_pairing.is_some() {
            format!("Switch to {}", option.host)
        } else {
            "Open Hosts".into()
        };
        let notice = if matched_pairing.is_some() {
            format!(
                "Selected {} on {} ({}). Your draft is saved here — tap Switch to {} to start on that host, or send here first and use Continue elsewhere.",
                option.preset.title(),
                option.host,
                option.route.label(),
                option.host,
            )
        } else {
            format!(
                "Selected {} on {} ({}). Your draft is saved here — open Hosts to pair or switch to {}, or send here first and use Continue elsewhere.",
                option.preset.title(),
                option.host,
                option.route.label(),
                option.host,
            )
        };
        return MobilePlanApplication::RemoteDraft(MobileRemoteDraftAction {
            target_pairing: matched_pairing,
            host_name: option.host.clone(),
            route: option.route.clone(),
            button_label,
            notice,
        });
    }

    if current_route != Some(&option.route) {
        MobilePlanApplication::SwitchLocalRoute(option.route.clone())
    } else if let Some(model) = option.model.as_ref().filter(|m| !m.trim().is_empty()) {
        MobilePlanApplication::SelectModel(model.clone())
    } else {
        MobilePlanApplication::KeepCurrentRoute {
            notice: format!(
                "Applied {} ({}). Review your prompt and tap Send when ready.",
                option.preset.title(),
                option.route.label()
            ),
        }
    }
}

/// Evaluate Mobile Portable Task readiness bound strictly to `(thread, selected_host, expected_route)`.
pub(crate) fn evaluate_mobile_portable_readiness<'a>(
    state: Option<&'a PortablePreflightState>,
    thread: &str,
    selected_host: Option<&str>,
    expected_route: Option<&Route>,
) -> (
    Option<&'a PortableTaskPreflight>,
    Option<PortableTaskDestination>,
    bool,
    Option<String>,
) {
    let Some(st) = state else {
        return (None, None, false, None);
    };
    let all_destinations = st
        .preflight
        .as_ref()
        .map(|pf| pf.destinations.as_slice())
        .unwrap_or(st.known_destinations.as_slice());
    let active_destination = selected_host
        .and_then(|id| all_destinations.iter().find(|d| d.id == id))
        .cloned();
    let Some(ready_pf) = st.ready_preflight(thread, selected_host, expected_route) else {
        return (None, active_destination, false, None);
    };
    let export_json = ready_pf.bundle.as_ref().map(|b| b.to_pretty_json());
    let can_continue = match (&active_destination, expected_route) {
        (Some(dest), Some(route)) => {
            ready_pf.can_continue && destination_move_block_reason(dest, route).is_none()
        }
        (Some(dest), None) => {
            ready_pf.can_continue
                && dest.online
                && dest.supports_move
                && dest.unavailable_reason.is_none()
        }
        (None, _) => false,
    };
    (
        Some(ready_pf),
        active_destination,
        can_continue,
        export_json,
    )
}

/// Format an ASCII-safe elapsed/age pill (`"just now"`, `"4m"`, `"2h"`).
pub(crate) fn compact_elapsed_label(timestamp_secs: i64, now_secs: i64) -> String {
    if timestamp_secs <= 0 || now_secs <= timestamp_secs {
        return "just now".into();
    }
    let delta = now_secs - timestamp_secs;
    if delta < 60 {
        format!("{delta}s")
    } else if delta < 3600 {
        format!("{}m", delta / 60)
    } else if delta < 86_400 {
        format!("{}h", delta / 3600)
    } else {
        format!("{}d", delta / 86_400)
    }
}

/// Never silently pre-select a preset that changes billing!
pub(crate) fn default_safe_mobile_preset(plan: &ExecutionPlan) -> Option<PlanPreset> {
    plan.options
        .iter()
        .find(|opt| !opt.billing_changes_from_current && !opt.remote_host)
        .or_else(|| {
            plan.options
                .iter()
                .find(|opt| !opt.billing_changes_from_current)
        })
        .or_else(|| plan.options.first())
        .map(|opt| opt.preset)
}

#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) fn truncate_mobile_draft_hint(draft: &str) -> Option<String> {
    let trimmed = draft.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() <= MAX_DRAFT_HINT_BYTES {
        return Some(trimmed.to_owned());
    }
    let mut end = MAX_DRAFT_HINT_BYTES;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    Some(trimmed[..end].to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::{
        asks::{Choice, Question},
        host_protocol::{AskView, Cursor, ScopeState, ScopeSynced, Server, Timeline, TimelineItem},
        live_catalog::LiveCatalogEvent,
        origin::{Ceiling, LinkedParent, Origin, ParentRef, Relation, WorkerMode},
        planner::PrivacyBadge,
        portable_task::{
            PORTABLE_TASK_SCHEMA_VERSION, PortableTaskBundle, PortableTaskSummary,
            PortableWorkspaceSnapshot,
        },
        runtime::Runtime,
        store::{Profile, Store},
        transcript::item::{FileChange, Item},
    };
    use serde_json::json;
    use std::path::PathBuf;

    fn sample_scope() -> Scope {
        Scope {
            project: PathBuf::from("/work/ox"),
            route: Route::CODEX_SUBSCRIPTION,
        }
    }

    fn worker_origin(
        job_id: u64,
        parent_scope: Option<Scope>,
        parent_session: Option<&str>,
        linked_host: Option<&str>,
    ) -> serde_json::Value {
        let parent_ref = ParentRef {
            project: parent_scope
                .as_ref()
                .map(|s| s.project.clone())
                .unwrap_or_else(|| PathBuf::from("/work/ox")),
            scope: parent_scope,
            runtime: Some(Runtime::Codex),
            session: parent_session.map(str::to_owned),
        };
        json!(Origin {
            linked: linked_host.map(|host| {
                Box::new(LinkedParent {
                    host: host.into(),
                    device: "dev-1".into(),
                    request_id: "req-1".into(),
                    parent: parent_ref.clone(),
                    verified_level: Ceiling::Write,
                    link_ceiling: Ceiling::Write,
                })
            }),
            relation: Relation::Worker,
            parent: parent_ref,
            launch: format!("launch-{job_id}"),
            by_operator: false,
            runtime: Runtime::Codex,
            route: Route::CODEX_SUBSCRIPTION,
            mode: WorkerMode::Session,
            job_id,
            requested: Ceiling::Write,
            ceiling: Ceiling::Write,
            source: None,
            started: None,
            decided: None,
            yolo: None,
            handoff: None,
            requested_model: None,
            pinned_model: None,
        })
    }

    #[test]
    fn mission_snapshot_classifies_needs_you_ready_and_working_cards() {
        let scope = sample_scope();
        let mut live = LiveSessions::default();
        live.apply(LiveCatalogEvent::Replace(
            scope.clone(),
            vec![
                SessionView {
                    id: "s-ask".into(),
                    title: "Approve migration".into(),
                    parent: None,
                    status: "idle".into(),
                    updated_at: 1_800_000_050,
                    capabilities: vec![],
                    detail: json!({}),
                },
                SessionView {
                    id: "s-term".into(),
                    title: "Interactive rebase".into(),
                    parent: None,
                    status: "idle".into(),
                    updated_at: 1_800_000_040,
                    capabilities: vec![],
                    detail: json!({"terminal": true}),
                },
                SessionView {
                    id: "s-ready".into(),
                    title: "Implement Execution Planner".into(),
                    parent: None,
                    status: "idle".into(),
                    updated_at: 1_800_000_030,
                    capabilities: vec![],
                    detail: json!({
                        "last_result": {
                            "turn": "t1",
                            "completed_at": 1_800_000_030,
                            "outcome": "completed"
                        },
                        "marks": {
                            "diff_summary": {
                                "files": 4,
                                "additions": 120,
                                "deletions": 18,
                                "screenshots": 2
                            }
                        }
                    }),
                },
                SessionView {
                    id: "s-work".into(),
                    title: "Run Android NDK checks".into(),
                    parent: None,
                    status: "running".into(),
                    updated_at: 1_800_000_060,
                    capabilities: vec![],
                    detail: json!({}),
                },
            ],
        ));
        live.apply(LiveCatalogEvent::Waiting(
            scope,
            ["s-ask".to_owned()].into_iter().collect(),
        ));

        let snap = build_mission_snapshot([(None, "mac-studio".to_owned(), &live)], 1_800_000_120);
        assert_eq!(snap.counts.working, 1);
        assert_eq!(snap.counts.needs_you, 2);
        assert_eq!(snap.counts.ready_for_review, 1);
        assert_eq!(
            snap.counts.home_status_line(),
            "1 working · 2 need you · 1 ready for review"
        );
        assert_eq!(snap.needs_you[0].kind, NeedsYouKind::Approval);
        assert_eq!(snap.needs_you[1].kind, NeedsYouKind::BlockedTerminal);
        assert_eq!(
            snap.ready[0].diff_label.as_deref(),
            Some("4 files (+120 -18)")
        );
        assert!(snap.ready[0].has_screenshots);
        assert_eq!(snap.working[0].title, "Run Android NDK checks");
        assert_eq!(compact_elapsed_label(1_800_000_060, 1_800_000_120), "1m");
    }

    #[test]
    fn mission_hierarchy_groups_live_and_saved_workers_and_reviews_across_harnesses_and_separates_orphans()
     {
        let project = PathBuf::from("/work/ox");
        let codex_scope = Scope {
            project: project.clone(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let claude_scope = Scope {
            project: project.clone(),
            route: Runtime::Claude.route(None),
        };
        let agy_scope = Scope {
            project: project.clone(),
            route: Route::acp_profile("gemini-team"),
        };
        let opencode_scope = Scope {
            project: project.clone(),
            route: Runtime::OpenCode.route(Some("openai/gpt-5".into())),
        };

        // Host A (local, pairing = None):
        // - Saved Codex lead `lead-saved` has a LIVE automated review worker `w-review`
        //   on Claude and a READY subagent `sub-codex` on Codex: saved lead must be pulled
        //   in as the lead card in `Working` (because running worker makes lead show LIVE)
        //   with both workers nested under it!
        // - Waiting Antigravity/ACP lead `lead-waiting` has a waiting worker `w-wait-child`:
        //   collapsed -> both reachable in `needs_you`; expanded -> child nested under lead
        //   and duplicate top-level shortcut disappears (`DESIGN.md:137`)!
        // - Linked-host worker `w-linked` (whose lead lives on another host) and orphan
        //   subagent `sub-orphan` on OpenCode -> grouped separately in `other_workers`!
        let saved_history = vec![(
            codex_scope.clone(),
            SessionView {
                id: "lead-saved".into(),
                title: "Wave 4 Architecture Lead".into(),
                parent: None,
                status: "idle".into(),
                updated_at: 1_800_000_010,
                capabilities: vec!["open".into()],
                detail: json!({}),
            },
        )];

        let mut host_a = LiveSessions::default();
        host_a.apply(LiveCatalogEvent::Replace(
            claude_scope.clone(),
            vec![SessionView {
                id: "w-review".into(),
                title: "Automated PR Review".into(),
                parent: Some("lead-saved".into()),
                status: "running".into(),
                updated_at: 1_800_000_090,
                capabilities: vec!["open".into()],
                detail: json!({
                    "worker": true,
                    "guardian_review": true,
                    "origin": worker_origin(
                        12,
                        Some(codex_scope.clone()),
                        Some("lead-saved"),
                        None,
                    ),
                }),
            }],
        ));
        host_a.apply(LiveCatalogEvent::Replace(
            codex_scope.clone(),
            vec![SessionView {
                id: "sub-codex".into(),
                title: "Verifier subagent".into(),
                parent: Some("lead-saved".into()),
                status: "idle".into(),
                updated_at: 1_800_000_070,
                capabilities: vec!["open".into()],
                detail: json!({
                    "last_result": {
                        "turn": "t-sub",
                        "completed_at": 1_800_000_070,
                        "outcome": "completed"
                    }
                }),
            }],
        ));
        host_a.apply(LiveCatalogEvent::Replace(
            agy_scope.clone(),
            vec![
                SessionView {
                    id: "lead-waiting".into(),
                    title: "ACP Migration Lead".into(),
                    parent: None,
                    status: "needs_input".into(),
                    updated_at: 1_800_000_100,
                    capabilities: vec!["open".into()],
                    detail: json!({}),
                },
                SessionView {
                    id: "w-wait-child".into(),
                    title: "ACP Schema Worker".into(),
                    parent: Some("lead-waiting".into()),
                    status: "needs_input".into(),
                    updated_at: 1_800_000_095,
                    capabilities: vec!["open".into()],
                    detail: json!({
                        "worker": true,
                        "origin": worker_origin(
                            19,
                            Some(agy_scope.clone()),
                            Some("lead-waiting"),
                            None,
                        ),
                    }),
                },
            ],
        ));
        host_a.apply(LiveCatalogEvent::Waiting(
            agy_scope.clone(),
            ["lead-waiting".to_owned(), "w-wait-child".to_owned()]
                .into_iter()
                .collect(),
        ));
        host_a.apply(LiveCatalogEvent::Replace(
            opencode_scope.clone(),
            vec![
                SessionView {
                    id: "w-linked".into(),
                    title: "Remote Linux Benchmark".into(),
                    parent: None,
                    status: "running".into(),
                    updated_at: 1_800_000_085,
                    capabilities: vec!["open".into()],
                    detail: json!({
                        "worker": true,
                        "origin": worker_origin(
                            31,
                            None,
                            Some("remote-lead-1"),
                            Some("studio-host-id"),
                        ),
                    }),
                },
                SessionView {
                    id: "sub-orphan".into(),
                    title: "Detached OpenCode Subagent".into(),
                    parent: Some("missing-parent-999".into()),
                    status: "idle".into(),
                    updated_at: 1_800_000_065,
                    capabilities: vec!["open".into()],
                    detail: json!({
                        "last_result": {
                            "turn": "t-oc",
                            "completed_at": 1_800_000_065,
                            "outcome": "completed"
                        }
                    }),
                },
            ],
        ));

        // Host B (paired host `Some("pair-b")`): Ready lead with completed automated review worker.
        let mut host_b = LiveSessions::default();
        host_b.apply(LiveCatalogEvent::Replace(
            codex_scope.clone(),
            vec![
                SessionView {
                    id: "b-lead".into(),
                    title: "Cross-host iOS Build".into(),
                    parent: None,
                    status: "idle".into(),
                    updated_at: 1_800_000_080,
                    capabilities: vec!["open".into()],
                    detail: json!({
                        "last_result": {
                            "turn": "tb1",
                            "completed_at": 1_800_000_080,
                            "outcome": "completed"
                        }
                    }),
                },
                SessionView {
                    id: "b-review".into(),
                    title: "Security Review".into(),
                    parent: Some("b-lead".into()),
                    status: "idle".into(),
                    updated_at: 1_800_000_082,
                    capabilities: vec!["open".into()],
                    detail: json!({
                        "worker": true,
                        "guardian_review": true,
                        "origin": worker_origin(
                            44,
                            Some(codex_scope.clone()),
                            Some("b-lead"),
                            None,
                        ),
                        "last_result": {
                            "turn": "tb2",
                            "completed_at": 1_800_000_082,
                            "outcome": "completed"
                        }
                    }),
                },
            ],
        ));

        let mut folds = MissionFoldState::default();
        // Default fold: `lead-waiting` has `rollup.waiting == 1 > 0`, so it defaults EXPANDED!
        let snap_expanded = build_mission_snapshot_with_hierarchy(
            [
                MissionHostSource {
                    pairing: None,
                    host_name: "macbook".into(),
                    live: &host_a,
                    saved_history: &saved_history,
                },
                MissionHostSource {
                    pairing: Some("pair-b".into()),
                    host_name: "mac-mini".into(),
                    live: &host_b,
                    saved_history: &[],
                },
            ],
            &folds,
            1_800_000_120,
        );

        // 1. Saved lead `lead-saved` is preserved as the `Working` lead card (never flattened!),
        //    with both `w-review` (REVIEW #12) and `sub-codex` (SUBAGENT) nested under it!
        assert_eq!(snap_expanded.working.len(), 1);
        let working_lead = &snap_expanded.working[0];
        assert_eq!(working_lead.target.thread, "lead-saved");
        assert_eq!(working_lead.title, "Wave 4 Architecture Lead");
        assert!(!working_lead.lead_is_live);
        assert_eq!(working_lead.workers.len(), 2);
        assert_eq!(working_lead.workers[0].target.thread, "w-review");
        assert!(working_lead.workers[0].is_automated_review);
        assert_eq!(working_lead.workers[0].role_badge(), "REVIEW #12");
        assert_eq!(working_lead.workers[1].target.thread, "sub-codex");
        assert_eq!(working_lead.workers[1].role_badge(), "SUBAGENT");
        assert_eq!(
            ascii_worker_disclosure_label(
                working_lead.rollup,
                working_lead.workers.len(),
                working_lead.expanded
            )
            .as_deref(),
            Some("> 2 WORKERS · 1 LIVE")
        );

        // 2. While `lead-waiting` is expanded in `Needs you`, `w-wait-child` is nested under
        //    `lead-waiting.workers` and its separate top-level shortcut disappears!
        assert_eq!(snap_expanded.needs_you.len(), 1);
        assert_eq!(snap_expanded.needs_you[0].target.thread, "lead-waiting");
        assert!(snap_expanded.needs_you[0].expanded);
        assert_eq!(snap_expanded.needs_you[0].workers.len(), 1);
        assert_eq!(
            snap_expanded.needs_you[0].workers[0].target.thread,
            "w-wait-child"
        );

        // Collapsing `lead-waiting` keeps `w-wait-child` directly reachable in `Needs you`
        // with its parent lead's title!
        folds.toggle_lead(&snap_expanded.needs_you[0].target, true);
        let snap_collapsed = build_mission_snapshot_with_hierarchy(
            [
                MissionHostSource {
                    pairing: None,
                    host_name: "macbook".into(),
                    live: &host_a,
                    saved_history: &saved_history,
                },
                MissionHostSource {
                    pairing: Some("pair-b".into()),
                    host_name: "mac-mini".into(),
                    live: &host_b,
                    saved_history: &[],
                },
            ],
            &folds,
            1_800_000_120,
        );
        assert_eq!(snap_collapsed.needs_you.len(), 2);
        let child_shortcut = snap_collapsed
            .needs_you
            .iter()
            .find(|c| c.target.thread == "w-wait-child")
            .expect("collapsed waiting worker remains directly reachable in Needs you");
        assert!(child_shortcut.detail.contains("Lead: ACP Migration Lead"));

        // 3. Paired Host B's ready lead preserves cross-host `pairing = Some("pair-b")`
        //    and nests its automated review worker `b-review`!
        assert_eq!(snap_expanded.ready.len(), 1);
        let ready_lead = &snap_expanded.ready[0];
        assert_eq!(ready_lead.target.pairing.as_deref(), Some("pair-b"));
        assert_eq!(ready_lead.target.thread, "b-lead");
        assert_eq!(ready_lead.workers.len(), 1);
        assert_eq!(
            ready_lead.workers[0].target.pairing.as_deref(),
            Some("pair-b")
        );
        assert_eq!(ready_lead.workers[0].target.thread, "b-review");
        assert_eq!(ready_lead.workers[0].role_badge(), "REVIEW #44");

        // 4. Unresolved/parentless workers (`w-linked` and `sub-orphan`) are grouped
        //    separately in `other_workers` (live first, then ready), never polluting leads!
        assert_eq!(snap_expanded.other_workers.len(), 2);
        assert_eq!(snap_expanded.other_workers[0].target.thread, "w-linked");
        assert_eq!(
            snap_expanded.other_workers[0].parent_label.as_deref(),
            Some("Lead on studio-host-id")
        );
        assert_eq!(snap_expanded.other_workers[1].target.thread, "sub-orphan");
        assert_eq!(
            snap_expanded.other_workers[1].parent_label.as_deref(),
            Some("Lead unavailable")
        );
    }

    #[test]
    fn producer_store_projection_feeds_typed_question_diff_and_screenshot_indicators_to_mission_control()
     {
        let scope = sample_scope();
        let profile = Profile {
            project: scope.project.clone(),
            route: scope.route.clone(),
            provider: "openai".into(),
        };
        let mut store = Store::remote_client(profile, |_, _| Ok("req-id".into()));
        let file_change_item = Item::FileChange {
            status: "completed".into(),
            changes: vec![
                FileChange::new(
                    "src/main.rs",
                    "--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1 +1,3 @@\n-old\n+new1\n+new2\n",
                ),
                FileChange::new(
                    "src/lib.rs",
                    "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-a\n+b\n",
                ),
            ],
        };
        let screenshot_item = Item::McpToolCall {
            status: "completed".into(),
            server: "playwright".into(),
            tool: "browser_take_screenshot".into(),
        };
        let mut t_ready = Timeline::default();
        t_ready.items.push(TimelineItem {
            turn: "turn-42".into(),
            id: "fc-1".into(),
            role: "tool".into(),
            text: "File changes".into(),
            detail: json!({"item": file_change_item, "output": ""}),
            revision: 1,
        });
        t_ready.items.push(TimelineItem {
            turn: "turn-42".into(),
            id: "shot-1".into(),
            role: "tool".into(),
            text: "browser_take_screenshot".into(),
            detail: json!({"item": screenshot_item, "output": ""}),
            revision: 2,
        });
        t_ready.detail = json!({
            "ready": true,
            "last_finished": "turn-42",
        });

        let question_ask = AskView {
            token: "tok-q1".into(),
            id: ox_desk_core::runtime::RequestId::Text("ask-q1".into()),
            thread: Some("thread-question".into()),
            turn: Some("turn-q".into()),
            item: None,
            title: "Clarify deployment target".into(),
            detail: String::new(),
            choices: vec![],
            choice_details: vec![],
            held_for_parent: false,
            questions: vec![Question {
                id: "target".into(),
                question: "Which cluster?".into(),
                header: "Cluster".into(),
                is_other: false,
                is_secret: false,
                multi_select: false,
                options: Some(vec![Choice {
                    label: "staging".into(),
                    description: "Safe rehearsal".into(),
                }]),
            }],
            command: None,
            changes: vec![],
            lock_screen: None,
            secret: None,
        };

        store.apply(ox_desk_core::links::LinkEvent::Host(Box::new(
            Server::Snapshot {
                cursor: Cursor {
                    epoch: "e1".into(),
                    seq: 1,
                },
                scopes: vec![ScopeState {
                    scope: scope.clone(),
                    connection: "ready".into(),
                    capabilities: vec![],
                    sessions: vec![
                        SessionView {
                            id: "thread-question".into(),
                            title: "Deploy Wave 4".into(),
                            parent: None,
                            status: "needs_input".into(),
                            updated_at: 1_800_000_090,
                            capabilities: vec!["open".into()],
                            detail: json!({
                                "row": {
                                    "id": "thread-question",
                                    "cwd": "/work/ox",
                                    "modelProvider": "openai",
                                    "updatedAt": 1_800_000_090,
                                    "name": "Deploy Wave 4"
                                }
                            }),
                        },
                        SessionView {
                            id: "thread-ready".into(),
                            title: "Browser verification".into(),
                            parent: None,
                            status: "idle".into(),
                            updated_at: 1_800_000_080,
                            capabilities: vec!["open".into()],
                            detail: json!({
                                "row": {
                                    "id": "thread-ready",
                                    "cwd": "/work/ox",
                                    "modelProvider": "openai",
                                    "updatedAt": 1_800_000_080,
                                    "name": "Browser verification"
                                },
                                "last_result": {
                                    "turn": "turn-42",
                                    "completed_at": 1_800_000_080,
                                    "outcome": "completed"
                                }
                            }),
                        },
                    ],
                    asks: vec![question_ask],
                    transcripts: [("thread-ready".to_owned(), t_ready)].into_iter().collect(),
                    detail: json!({}),
                    synced: ScopeSynced::default(),
                }],
            },
        )));

        // Produce `ScopeState` from `Store::host_snapshot` (which calls `Store::session_view` in `projection.rs`)!
        let produced = store.host_snapshot(&scope);
        let mut live = LiveSessions::default();
        live.apply(LiveCatalogEvent::Replace(scope.clone(), produced.sessions));
        live.apply(LiveCatalogEvent::Waiting(
            scope,
            ["thread-question".to_owned()].into_iter().collect(),
        ));

        let snap = build_mission_snapshot([(None, "studio".into(), &live)], 1_800_000_100);
        assert_eq!(snap.needs_you.len(), 1);
        assert_eq!(snap.needs_you[0].target.thread, "thread-question");
        assert_eq!(
            snap.needs_you[0].kind,
            NeedsYouKind::Question,
            "Question asks projected by Store::session_view must classify as NeedsYouKind::Question"
        );

        assert_eq!(snap.ready.len(), 1);
        assert_eq!(snap.ready[0].target.thread, "thread-ready");
        assert_eq!(
            snap.ready[0].diff_label.as_deref(),
            Some("2 files (+3 -2)"),
            "Diff summary projected by Store::session_view must flow end-to-end into Ready card"
        );
        assert!(
            snap.ready[0].has_screenshots,
            "Screenshot indicator projected by Store::session_view must flow end-to-end into Ready card"
        );
    }

    #[test]
    fn pending_turn_review_waits_through_paired_host_switch_and_transcript_load_then_opens_or_cancels()
     {
        let scope = sample_scope();
        let pending = PendingTurnReview {
            pairing: Some("pair-studio".into()),
            scope: scope.clone(),
            thread: "thread-ready".into(),
        };

        // 1. Still on old host while paired-host switch is in flight -> Wait.
        assert_eq!(
            pending.resolve(Some("pair-laptop"), None, None, true, false, false),
            TurnReviewResolution::Wait
        );
        // 2. Switched to target host, catalog open still in flight -> Wait.
        assert_eq!(
            pending.resolve(Some("pair-studio"), Some(&scope), None, true, false, true),
            TurnReviewResolution::Wait
        );
        // 3. Target thread selected, transcript still loading -> Wait.
        assert_eq!(
            pending.resolve(
                Some("pair-studio"),
                Some(&scope),
                Some("thread-ready"),
                false,
                false,
                true,
            ),
            TurnReviewResolution::Wait
        );
        // 4. Transcript finished loading on target host/scope/thread -> OpenReview!
        assert_eq!(
            pending.resolve(
                Some("pair-studio"),
                Some(&scope),
                Some("thread-ready"),
                false,
                true,
                false,
            ),
            TurnReviewResolution::OpenReview
        );
        // 5. User navigated to a different settled conversation -> Cancel.
        assert_eq!(
            pending.resolve(
                Some("pair-studio"),
                Some(&scope),
                Some("other-thread"),
                false,
                true,
                false,
            ),
            TurnReviewResolution::Cancel
        );
    }

    #[test]
    fn mobile_execution_plan_application_surfaces_actionable_remote_draft_step_instead_of_silent_noop()
     {
        let remote_opt = PlanOption {
            preset: PlanPreset::ParallelFleet,
            route: Route::CODEX_SUBSCRIPTION,
            model: None,
            host: "mac-studio".into(),
            host_id: Some("host-studio-uuid".into()),
            remote_host: true,
            billing_label: "Subscription".into(),
            quota_remaining_pct: Some(90),
            quota_reset_at: None,
            host_load_label: "1 active".into(),
            privacy_badge: PrivacyBadge::Private,
            tradeoff_badges: vec![],
            policy_matches: vec![],
            billing_changes_from_current: false,
            warnings: vec![],
        };

        // Active thread -> opens Portable Task preflight ("Continue elsewhere…") when route matches.
        assert_eq!(
            plan_mobile_execution_application(
                &remote_opt,
                Some("t-active"),
                false,
                Some(&Route::CODEX_SUBSCRIPTION),
                Some("pair-studio".into()),
            ),
            MobilePlanApplication::OpenPortableTask {
                host_id: Some("host-studio-uuid".into()),
            }
        );

        // Active thread + route-incompatible remote option (e.g. from an older host or stale plan) ->
        // must NEVER open Portable Task against a blocked destination; guides user to start a new session!
        let mismatched_remote_opt = PlanOption {
            route: Route::codex_api("openai/gpt-5-mini".into()),
            billing_changes_from_current: true,
            ..remote_opt.clone()
        };
        match plan_mobile_execution_application(
            &mismatched_remote_opt,
            Some("t-active"),
            false,
            Some(&Route::CODEX_SUBSCRIPTION),
            Some("pair-studio".into()),
        ) {
            MobilePlanApplication::RemoteDraft(action) => {
                assert_eq!(action.target_pairing.as_deref(), Some("pair-studio"));
                assert_eq!(action.route, Route::codex_api("openai/gpt-5-mini".into()));
                assert!(action.notice.contains("cannot change routes mid-thread"));
            }
            other => panic!(
                "expected RemoteDraft guard for mismatched active session route, got {other:?}"
            ),
        }

        // Active thread + unknown active route (`None`) ->
        // must not preselect a remote destination without route confirmation.
        match plan_mobile_execution_application(
            &remote_opt,
            Some("t-active"),
            false,
            None,
            Some("pair-studio".into()),
        ) {
            MobilePlanApplication::RemoteDraft(action) => {
                assert_eq!(action.target_pairing.as_deref(), Some("pair-studio"));
                assert_eq!(action.route, Route::CODEX_SUBSCRIPTION);
                assert!(action.notice.contains("cannot change routes mid-thread"));
                assert!(action.notice.contains("its current route"));
            }
            other => panic!(
                "expected RemoteDraft guard when active session route is unknown, got {other:?}"
            ),
        }

        // Unstarted draft (`owner == None` or `creating == true`) with paired host ->
        // preserves draft and returns actionable 1-tap `Switch to mac-studio` notice!
        match plan_mobile_execution_application(
            &remote_opt,
            None,
            true,
            Some(&Route::CODEX_SUBSCRIPTION),
            Some("pair-studio".into()),
        ) {
            MobilePlanApplication::RemoteDraft(action) => {
                assert_eq!(action.target_pairing.as_deref(), Some("pair-studio"));
                assert_eq!(action.button_label, "Switch to mac-studio");
                assert!(action.notice.contains("mac-studio"));
                assert!(action.notice.contains("draft is saved"));
            }
            other => panic!("expected RemoteDraft action, got {other:?}"),
        }

        // Unstarted draft when remote fleet host is not yet paired on this phone ->
        // offers `Open Hosts` action and clear guidance!
        match plan_mobile_execution_application(
            &remote_opt,
            Some("draft-placeholder"),
            true,
            Some(&Route::CODEX_SUBSCRIPTION),
            None,
        ) {
            MobilePlanApplication::RemoteDraft(action) => {
                assert_eq!(action.target_pairing, None);
                assert_eq!(action.button_label, "Open Hosts");
                assert!(action.notice.contains("open Hosts"));
            }
            other => panic!("expected RemoteDraft action, got {other:?}"),
        }
    }

    #[test]
    fn mobile_portable_readiness_clears_when_switching_from_passing_host_a_to_host_b() {
        let route = Route::CODEX_SUBSCRIPTION;
        let host_a = PortableTaskDestination {
            id: "host-a".into(),
            name: "Mac A".into(),
            online: true,
            supports_move: true,
            supports_portable_task: true,
            may_sync_memory: true,
            has_project: true,
            os: Some("macos".into()),
            routes: vec![route.clone()],
            routes_known: true,
            capabilities: vec!["macos".into(), "codex".into()],
            capabilities_verified: true,
            unavailable_reason: None,
        };
        let host_b = PortableTaskDestination {
            id: "host-b".into(),
            name: "Box B".into(),
            online: false,
            supports_move: false,
            supports_portable_task: false,
            may_sync_memory: true,
            has_project: false,
            os: Some("linux".into()),
            routes: vec![],
            routes_known: true,
            capabilities: vec![],
            capabilities_verified: true,
            unavailable_reason: Some("Offline".into()),
        };
        let pf_a = PortableTaskPreflight {
            thread: "t-mob".into(),
            destination_host: Some("host-a".into()),
            summary: PortableTaskSummary::default(),
            destinations: vec![host_a.clone(), host_b.clone()],
            checks: vec![],
            stale_memories: vec![],
            can_continue: true,
            bundle: Some(Box::new(PortableTaskBundle {
                schema_version: PORTABLE_TASK_SCHEMA_VERSION,
                created_at: 1,
                source_host_id: "src".into(),
                source_host_name: "src".into(),
                source_session: "t-mob".into(),
                source_route: route.clone(),
                title: "T".into(),
                objective: "Obj".into(),
                handoff_excerpt: vec![],
                total_items: 0,
                omitted_items: 0,
                context_chips: vec![],
                queued_prompts: vec![],
                workspace: PortableWorkspaceSnapshot::default(),
                workers: vec![],
                verification_summary: None,
                memories: vec![],
                withheld_sensitive_memories: 0,
                ..Default::default()
            })),
        };
        let state_a = PortablePreflightState {
            request_id: None,
            loading: false,
            thread: "t-mob".into(),
            requested_destination: Some("host-a".into()),
            destination_host: Some("host-a".into()),
            target_route: Some(route.clone()),
            known_destinations: vec![host_a, host_b],
            last_request: None,
            preflight: Some(pf_a),
            error: None,
            last_memory_status: None,
        };

        let (ready_a, _, can_cont_a, export_a) = evaluate_mobile_portable_readiness(
            Some(&state_a),
            "t-mob",
            Some("host-a"),
            Some(&route),
        );
        assert!(ready_a.is_some());
        assert!(can_cont_a);
        assert!(export_a.is_some());

        let (ready_b, _, can_cont_b, export_b) = evaluate_mobile_portable_readiness(
            Some(&state_a),
            "t-mob",
            Some("host-b"),
            Some(&route),
        );
        assert!(ready_b.is_none());
        assert!(!can_cont_b);
        assert!(export_b.is_none());

        let (ready_export, _, can_cont_export, export_only) =
            evaluate_mobile_portable_readiness(Some(&state_a), "t-mob", None, Some(&route));
        assert!(ready_export.is_none());
        assert!(!can_cont_export);
        assert!(export_only.is_none());
    }

    #[test]
    fn mobile_planner_default_never_silently_preselects_billing_change() {
        let opt = |preset, billing_changes| PlanOption {
            preset,
            route: Route::CODEX_SUBSCRIPTION,
            model: None,
            host: "mac-studio".into(),
            host_id: None,
            remote_host: false,
            billing_label: "Subscription".into(),
            quota_remaining_pct: Some(80),
            quota_reset_at: None,
            host_load_label: "idle".into(),
            privacy_badge: PrivacyBadge::Private,
            tradeoff_badges: vec![],
            policy_matches: vec![],
            billing_changes_from_current: billing_changes,
            warnings: vec![],
        };
        let plan = ExecutionPlan {
            current_route: Route::CODEX_SUBSCRIPTION,
            current_model: None,
            current_host: "mac-studio".into(),
            generated_at: 1,
            options: vec![
                opt(PlanPreset::FastApi, true),
                opt(PlanPreset::CurrentSubscription, false),
            ],
            unavailable: vec![],
        };
        assert_eq!(
            default_safe_mobile_preset(&plan),
            Some(PlanPreset::CurrentSubscription)
        );
        assert_eq!(truncate_mobile_draft_hint("   "), None);
        assert_eq!(
            truncate_mobile_draft_hint("  route banking prompt  ").as_deref(),
            Some("route banking prompt")
        );
    }
}
