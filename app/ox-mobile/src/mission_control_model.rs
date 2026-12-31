//! Pure, host-testable model for Mobile Mission Control (Decision-First Home),
//! Fleet-Summary Live Activity counts, and pre-run Execution Planner safety rules.

use crate::{defined_projects::Status, live_sessions::LiveSessions};
use ox_desk_core::{
    host_protocol::{Scope, SessionOutcome, SessionView},
    mission_control::{MissionCounts, NeedsYouKind},
    planner::{ExecutionPlan, MAX_DRAFT_HINT_BYTES, PlanPreset},
    quota_resume::QuotaResumeView,
};

/// How long a completed session remains surfaced in `Ready for review` on Mission Control.
pub(crate) const READY_REVIEW_WINDOW_SECS: i64 = 12 * 3600;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MissionTarget {
    /// `None` for the currently active host, `Some(pairing)` for another paired host.
    pub(crate) pairing: Option<String>,
    pub(crate) host_name: String,
    pub(crate) scope: Scope,
    pub(crate) thread: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MobileNeedsYouCard {
    pub(crate) target: MissionTarget,
    pub(crate) title: String,
    pub(crate) kind: NeedsYouKind,
    pub(crate) detail: String,
    pub(crate) updated_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MobileReadyCard {
    pub(crate) target: MissionTarget,
    pub(crate) title: String,
    pub(crate) completed_at: i64,
    pub(crate) diff_label: Option<String>,
    pub(crate) has_screenshots: bool,
    pub(crate) is_worker: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MobileWorkingCard {
    pub(crate) target: MissionTarget,
    pub(crate) title: String,
    pub(crate) runtime_label: String,
    pub(crate) updated_at: i64,
    pub(crate) is_worker: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MissionSnapshot {
    pub(crate) counts: MissionCounts,
    pub(crate) needs_you: Vec<MobileNeedsYouCard>,
    pub(crate) ready: Vec<MobileReadyCard>,
    pub(crate) working: Vec<MobileWorkingCard>,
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

fn row_diff_and_screenshots(row: &SessionView) -> (Option<String>, bool) {
    let diff_obj = &row.detail["marks"]["diff_summary"];
    let files = diff_obj["files"]
        .as_u64()
        .or_else(|| row.detail["changed_files"].as_u64());
    let add = diff_obj["additions"].as_u64();
    let del = diff_obj["deletions"].as_u64();
    let diff_label = match (files, add, del) {
        (Some(f), Some(a), Some(d)) if f > 0 || a > 0 || d > 0 => {
            Some(format!("{f} files (+{a} -{d})"))
        }
        (None, Some(a), Some(d)) if a > 0 || d > 0 => Some(format!("+{a} -{d}")),
        (Some(f), _, _) if f > 0 => Some(format!("{f} {}", if f == 1 { "file" } else { "files" })),
        _ => None,
    };
    let has_screenshots = row.detail["marks"]["has_screenshots"] == true
        || diff_obj["screenshots"].as_u64().is_some_and(|n| n > 0);
    (diff_label, has_screenshots)
}

/// Build an ordered [`MissionSnapshot`] across one or more hosts' [`LiveSessions`].
pub(crate) fn build_mission_snapshot<'a>(
    hosts: impl IntoIterator<Item = (Option<String>, String, &'a LiveSessions)>,
    now_secs: i64,
) -> MissionSnapshot {
    let mut needs_you = Vec::new();
    let mut ready = Vec::new();
    let mut working = Vec::new();

    for (pairing, host_name, live) in hosts {
        for (scope, sessions) in &live.sessions {
            for row in sessions.values() {
                if live.archived_id(scope, &row.id) {
                    continue;
                }
                let waiting = live
                    .waiting
                    .get(scope)
                    .is_some_and(|ids| ids.contains(&row.id));
                let status = crate::defined_projects::session_status(&row.status, waiting);
                let (role, _) = crate::session_tree::classify_session(row);
                let is_worker = role.is_subordinate();
                let title = display_title(row);
                let target = MissionTarget {
                    pairing: pairing.clone(),
                    host_name: host_name.clone(),
                    scope: scope.clone(),
                    thread: row.id.clone(),
                };

                if status == Status::NeedsApproval {
                    let kind = if row.detail["waiting_kind"].as_str() == Some("question") {
                        NeedsYouKind::Question
                    } else {
                        NeedsYouKind::Approval
                    };
                    needs_you.push(MobileNeedsYouCard {
                        target,
                        title,
                        kind,
                        detail: format!("{} · {}", host_name, scope.route.label()),
                        updated_at: row.updated_at,
                    });
                    continue;
                }

                if let Some(qr) = row_quota_resume(row) {
                    needs_you.push(MobileNeedsYouCard {
                        target,
                        title,
                        kind: NeedsYouKind::QuotaReset,
                        detail: qr.banner_text(now_secs),
                        updated_at: row.updated_at,
                    });
                    continue;
                }

                if row_in_terminal(row) {
                    needs_you.push(MobileNeedsYouCard {
                        target,
                        title,
                        kind: NeedsYouKind::BlockedTerminal,
                        detail: format!(
                            "Active in stock {} terminal on {}",
                            scope.route.runtime.name(),
                            host_name
                        ),
                        updated_at: row.updated_at,
                    });
                    continue;
                }

                if status == Status::Live {
                    working.push(MobileWorkingCard {
                        target,
                        title,
                        runtime_label: scope.route.label(),
                        updated_at: row.updated_at,
                        is_worker,
                    });
                    continue;
                }

                if let Some(res) = row.last_result()
                    && res.outcome == SessionOutcome::Completed
                    && (now_secs <= 0
                        || now_secs.saturating_sub(res.completed_at) <= READY_REVIEW_WINDOW_SECS)
                {
                    let (diff_label, has_screenshots) = row_diff_and_screenshots(row);
                    ready.push(MobileReadyCard {
                        target,
                        title,
                        completed_at: res.completed_at,
                        diff_label,
                        has_screenshots,
                        is_worker,
                    });
                }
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

    let counts = MissionCounts {
        working: working.len(),
        needs_you: needs_you.len(),
        ready_for_review: ready.len(),
    };

    MissionSnapshot {
        counts,
        needs_you,
        ready,
        working,
    }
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
        live_catalog::LiveCatalogEvent,
        planner::{PlanOption, PrivacyBadge},
        runtime::Route,
    };
    use serde_json::json;
    use std::path::PathBuf;

    fn sample_scope() -> Scope {
        Scope {
            project: PathBuf::from("/work/ox"),
            route: Route::CODEX_SUBSCRIPTION,
        }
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
