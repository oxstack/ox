//! Portable Development Task ("Continue elsewhere") bundle schema, sensitivity-gated
//! memory packer, and destination host capability preflight.
//!
//! Security & mixed-release invariants (`AGENTS.md` & `SECURITY.md`):
//! - Additive versioned schema (`PORTABLE_TASK_SCHEMA_VERSION = 1`) with `#[serde(default)]`
//!   so legacy `move_bundle` readers stay unaffected and newer fields survive mixed releases.
//! - Strictly enforces `route_sensitivity_ceiling` and cross-host isolation:
//!   `Sensitivity::LocalOnly` memories are NEVER packed into any bundle bound for another host,
//!   an exported bundle, or a route whose sensitivity ceiling is below `LocalOnly`.

use crate::{
    handoff::Carried,
    memory::route_sensitivity_ceiling,
    runtime::{Route, Runtime},
};
use ox_memory::{FreshnessContext, Kind, MemoryEntry, Scope, Sensitivity, evaluate_freshness};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const CAPABILITY: &str = "portable_task";
pub const MEMORY_FRESHNESS_CAPABILITY: &str = "memory_freshness";
pub const PORTABLE_TASK_SCHEMA_VERSION: u32 = 1;
pub const PORTABLE_BUNDLE_FILENAME: &str = "portable-task-v1.json";

/// Status of a single destination capability preflight check.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PreflightStatus {
    Ready,
    Warning,
    Blocked,
}

impl PreflightStatus {
    /// Desktop glyph (`✓` or `!`).
    pub fn desktop_glyph(self) -> &'static str {
        match self {
            Self::Ready => "✓",
            Self::Warning | Self::Blocked => "!",
        }
    }

    /// ASCII-safe Mobile glyph (`+` or `!`, safe across all Android Noto/Roboto fonts).
    pub fn mobile_glyph(self) -> &'static str {
        match self {
            Self::Ready => "OK",
            Self::Warning | Self::Blocked => "!",
        }
    }
}

/// One crisp preflight readiness row shown before clicking "Continue on <host>".
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PortablePreflightCheck {
    pub status: PreflightStatus,
    /// `"repo"`, `"runtime"`, `"capability"`, `"worktree"`, or `"sensitivity"`.
    pub kind: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Summary of the working-tree state captured for a portable task.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PortableWorkspaceSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_ref: Option<String>,
    #[serde(default)]
    pub dirty_files: usize,
    #[serde(default)]
    pub additions: usize,
    #[serde(default)]
    pub deletions: usize,
    /// Bounded, `O_NOFOLLOW`-verified UTF-8 patch excerpt for dirty tracked/untracked files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch_excerpt: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub patch_truncated: bool,
}

/// Summary of a linked worker job associated with the portable task's lead session.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PortableWorkerSummary {
    pub job_id: u64,
    pub runtime: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_ref: Option<String>,
}

/// Non-sensitive `ox-memory` item carried inside a [`PortableTaskBundle`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PortableMemoryItem {
    pub id: String,
    pub scope: String,
    pub kind: String,
    pub sensitivity: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applies_to_capability: Option<String>,
}

/// Stale memory entry surfaced in the Continue Elsewhere / Memory review card for operator action.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PortableStaleMemory {
    pub id: String,
    pub seq: u64,
    pub scope: String,
    pub kind: String,
    pub sensitivity: String,
    pub text: String,
    pub stale_reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_since: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applies_to_capability: Option<String>,
}

/// Versioned, self-contained Portable Development Task bundle.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PortableTaskBundle {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub created_at: i64,
    pub source_host_id: String,
    pub source_host_name: String,
    pub source_session: String,
    pub source_route: Route,
    pub title: String,
    pub objective: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handoff_excerpt: Vec<Carried>,
    #[serde(default)]
    pub total_items: u32,
    #[serde(default)]
    pub omitted_items: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_chips: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued_prompts: Vec<String>,
    #[serde(default)]
    pub workspace: PortableWorkspaceSnapshot,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workers: Vec<PortableWorkerSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub memories: Vec<PortableMemoryItem>,
    /// Count only (no IDs or text) of `LocalOnly` or above-ceiling memories withheld from export.
    #[serde(default)]
    pub withheld_sensitive_memories: usize,
}

fn default_schema_version() -> u32 {
    PORTABLE_TASK_SCHEMA_VERSION
}

impl PortableTaskBundle {
    /// Format this bundle as pretty-printed JSON for clipboard or file export.
    pub fn to_pretty_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }
}

/// Compact summary chips displayed at the top of the Continue Elsewhere sheet.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PortableTaskSummary {
    pub title: String,
    pub objective: String,
    pub carried_items: u32,
    pub total_items: u32,
    pub context_chip_count: usize,
    pub queued_prompt_count: usize,
    pub dirty_files: usize,
    pub additions: usize,
    pub deletions: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_ref: Option<String>,
    pub active_workers: usize,
    pub completed_workers: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_summary: Option<String>,
    pub included_memories: usize,
    pub withheld_sensitive_memories: usize,
}

fn default_true() -> bool {
    true
}

/// One candidate destination host offered in the Continue Elsewhere picker.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PortableTaskDestination {
    pub id: String,
    pub name: String,
    pub online: bool,
    pub supports_move: bool,
    pub has_project: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<Route>,
    /// Whether the destination host's route inventory is authoritative (`worker_routes_known`).
    #[serde(default = "default_true")]
    pub routes_known: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    /// True when the destination host explicitly reported probed capability evidence
    /// (rather than only OS / runtime metadata from an older release).
    #[serde(default)]
    pub capabilities_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
}

/// Shared move-eligibility check matching `move_send` / `move_receive` requirements:
/// online destination, runtime supports session moves, destination advertises
/// `supports_session_moves` + applicable move grant (`dest.supports_move`), and the
/// exact target billing route is known and available on the destination host.
pub fn destination_move_block_reason(
    dest: &PortableTaskDestination,
    target_route: &Route,
) -> Option<String> {
    if !dest.online {
        return Some(
            dest.unavailable_reason
                .clone()
                .unwrap_or_else(|| format!("{} is offline.", dest.name)),
        );
    }
    if !target_route.runtime.supports_session_moves() {
        return Some(format!(
            "{} does not support live session moves; export the portable bundle or use handoff.",
            target_route.runtime.name()
        ));
    }
    if !dest.supports_move {
        return Some(dest.unavailable_reason.clone().unwrap_or_else(|| {
            format!(
                "Session moves are not enabled or supported on {}.",
                dest.name
            )
        }));
    }
    if !dest.routes_known || !dest.routes.contains(target_route) {
        return Some(format!(
            "{} is unavailable on {}.",
            target_route.label(),
            dest.name
        ));
    }
    None
}

/// Client request for `Action::PreflightPortableTask`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PortablePreflightRequest {
    pub thread: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_route: Option<Route>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_chips: Vec<String>,
    #[serde(default)]
    pub include_export_bundle: bool,
}

impl PortablePreflightRequest {
    pub fn is_valid(&self) -> bool {
        !self.thread.trim().is_empty()
            && self.thread.len() <= 256
            && !self.thread.chars().any(char::is_control)
            && self
                .destination_host
                .as_deref()
                .is_none_or(|d| d.len() <= 128 && !d.chars().any(char::is_control))
            && self.context_chips.len() <= 32
            && self.context_chips.iter().all(|c| c.len() <= 256)
    }
}

/// Host reply to `Action::PreflightPortableTask`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PortableTaskPreflight {
    pub thread: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_host: Option<String>,
    pub summary: PortableTaskSummary,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub destinations: Vec<PortableTaskDestination>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<PortablePreflightCheck>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stale_memories: Vec<PortableStaleMemory>,
    pub can_continue: bool,
    /// Populated when `include_export_bundle` is true (or for clipboard/file export).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle: Option<Box<PortableTaskBundle>>,
}

/// Lifecycle mutation requested on an `ox-memory` entry from a session surface.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum MemoryLifecycleAction {
    Reverify {
        id: String,
    },
    Keep {
        id: String,
    },
    Update {
        id: String,
        expected_seq: u64,
        text: String,
    },
    Forget {
        id: String,
    },
}

impl MemoryLifecycleAction {
    pub fn is_valid(&self) -> bool {
        let valid_id = |id: &str| {
            let t = id.trim();
            !t.is_empty() && t.len() <= 64 && !t.chars().any(char::is_control)
        };
        match self {
            Self::Reverify { id } | Self::Keep { id } | Self::Forget { id } => valid_id(id),
            Self::Update { id, text, .. } => {
                valid_id(id)
                    && !text.trim().is_empty()
                    && text.len() <= ox_memory::MAX_TEXT_CHARS * 4
            }
        }
    }
}

/// Filter project/global/host memories for a portable bundle, strictly enforcing
/// `route_sensitivity_ceiling` and never exporting `LocalOnly` entries off-host!
///
/// Returns `(included_portable_items, withheld_count, stale_entries, required_capabilities)`.
pub fn select_portable_memories(
    entries: &[MemoryEntry],
    project_id: &str,
    local_host_id: &str,
    destination_host_id: Option<&str>,
    target_route: &Route,
    freshness: &FreshnessContext,
) -> (
    Vec<PortableMemoryItem>,
    usize,
    Vec<PortableStaleMemory>,
    BTreeSet<String>,
) {
    let cross_host = destination_host_id.is_none_or(|dest| dest != local_host_id);
    // Remote or exported bundles NEVER include LocalOnly entries, regardless of env flags!
    let route_ceiling = route_sensitivity_ceiling(target_route);
    let effective_ceiling = if cross_host {
        route_ceiling.min(Sensitivity::Private)
    } else {
        route_ceiling
    };

    let mut included = Vec::new();
    let mut withheld = 0usize;
    let mut stale = Vec::new();
    let mut required_capabilities = BTreeSet::new();

    for entry in entries {
        if entry.deleted
            || !entry
                .scope
                .applies_to(Some(project_id), Some(local_host_id))
        {
            continue;
        }
        if let Some(cap) = entry
            .applies_to_capability
            .as_deref()
            .and_then(ox_memory::normalize_capability)
        {
            required_capabilities.insert(cap);
        }
        if let Some(reason) = evaluate_freshness(entry, freshness) {
            stale.push(PortableStaleMemory {
                id: entry.id.clone(),
                seq: entry.seq,
                scope: entry.scope.short_label().to_owned(),
                kind: entry.kind.as_str().to_owned(),
                sensitivity: entry.sensitivity.as_str().to_owned(),
                text: entry.text.clone(),
                stale_reason: reason,
                stale_since: entry.stale_since.or(Some(freshness.now_secs)),
                verified_at: entry.verified_at,
                verified_host: entry.verified_host.clone(),
                applies_to_capability: entry.applies_to_capability.clone(),
            });
        }
        if entry.sensitivity > effective_ceiling
            || (cross_host && matches!(entry.scope, Scope::Host(_)))
        {
            withheld += 1;
            continue;
        }
        // Skip stale facts from automatic injection into portable bundle while still surfacing
        // them in `stale_memories` so the operator can Reverify / Update / Keep / Forget!
        if evaluate_freshness(entry, freshness).is_some() && entry.kind == Kind::Fact {
            continue;
        }
        included.push(PortableMemoryItem {
            id: entry.id.clone(),
            scope: entry.scope.short_label().to_owned(),
            kind: entry.kind.as_str().to_owned(),
            sensitivity: entry.sensitivity.as_str().to_owned(),
            text: entry.text.clone(),
            pinned: entry.pin,
            verified_at: entry.verified_at,
            verified_host: entry.verified_host.clone(),
            applies_to_capability: entry.applies_to_capability.clone(),
        });
    }

    (included, withheld, stale, required_capabilities)
}

/// Evaluate structured preflight readiness checks against a chosen destination host.
pub fn evaluate_portable_preflight(
    destination: Option<&PortableTaskDestination>,
    target_route: &Route,
    dirty_files: usize,
    has_checkpoint_or_patch: bool,
    withheld_sensitive_memories: usize,
    required_capabilities: &BTreeSet<String>,
) -> (Vec<PortablePreflightCheck>, bool) {
    let Some(dest) = destination else {
        // Export bundle preflight (no live remote host selected).
        let mut checks = vec![
            PortablePreflightCheck {
                status: PreflightStatus::Ready,
                kind: "worktree".into(),
                label: if dirty_files == 0 {
                    "clean working tree".into()
                } else {
                    format!("dirty snapshot captured ({dirty_files} files)")
                },
                detail: (dirty_files > 0 && has_checkpoint_or_patch)
                    .then(|| "Bounded working-tree patch included in portable bundle.".into()),
            },
            PortablePreflightCheck {
                status: if withheld_sensitive_memories > 0 {
                    PreflightStatus::Warning
                } else {
                    PreflightStatus::Ready
                },
                kind: "sensitivity".into(),
                label: if withheld_sensitive_memories > 0 {
                    format!(
                        "sensitivity policy check ({withheld_sensitive_memories} local-only kept here)"
                    )
                } else {
                    "sensitivity policy check".into()
                },
                detail: (withheld_sensitive_memories > 0).then(|| {
                    "Local-only and host-scoped memories never leave this computer.".into()
                }),
            },
        ];
        if !required_capabilities.is_empty() {
            let list = required_capabilities
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            checks.push(PortablePreflightCheck {
                status: PreflightStatus::Warning,
                kind: "capability".into(),
                label: format!("verify target capabilities ({list})"),
                detail: Some("Ensure the target machine provides these capabilities.".into()),
            });
        }
        return (checks, false);
    };

    let mut checks = Vec::new();
    let mut blocked = !dest.online;

    if !dest.online {
        checks.push(PortablePreflightCheck {
            status: PreflightStatus::Blocked,
            kind: "host".into(),
            label: format!("{} is offline", dest.name),
            detail: dest.unavailable_reason.clone(),
        });
    }

    // 1. Session move eligibility & repo availability (matching `move_send` / `move_receive`)
    if !target_route.runtime.supports_session_moves() {
        blocked = true;
        checks.push(PortablePreflightCheck {
            status: PreflightStatus::Blocked,
            kind: "repo".into(),
            label: format!(
                "{} does not support live session moves",
                target_route.runtime.name()
            ),
            detail: Some("Export the portable bundle or start a cross-runtime handoff.".into()),
        });
    } else if !dest.supports_move {
        blocked = true;
        checks.push(PortablePreflightCheck {
            status: PreflightStatus::Blocked,
            kind: "repo".into(),
            label: "session moves unavailable on destination".into(),
            detail: Some(dest.unavailable_reason.clone().unwrap_or_else(|| {
                format!(
                    "Enable move acceptance and ensure {} supports session moves.",
                    dest.name
                )
            })),
        });
    } else if dest.has_project {
        checks.push(PortablePreflightCheck {
            status: PreflightStatus::Ready,
            kind: "repo".into(),
            label: "repo available · session moves enabled".into(),
            detail: None,
        });
    } else {
        checks.push(PortablePreflightCheck {
            status: PreflightStatus::Ready,
            kind: "repo".into(),
            label: "repo bundle staged on move".into(),
            detail: None,
        });
    }

    // 2. Runtime & exact compatible route availability (`move_send` / `move_receive` require exact route match)
    let has_exact_route = dest.routes_known && dest.routes.contains(target_route);
    let has_runtime = dest
        .routes
        .iter()
        .any(|r| r.runtime == target_route.runtime);
    if has_exact_route {
        checks.push(PortablePreflightCheck {
            status: PreflightStatus::Ready,
            kind: "runtime".into(),
            label: format!("runtime installed ({})", target_route.runtime.name()),
            detail: Some(target_route.label()),
        });
    } else if has_runtime {
        blocked = true;
        checks.push(PortablePreflightCheck {
            status: PreflightStatus::Blocked,
            kind: "runtime".into(),
            label: format!(
                "{} installed (billing route unavailable on {})",
                target_route.runtime.name(),
                dest.name
            ),
            detail: Some(format!(
                "Session moves require exact route {} on {}.",
                target_route.label(),
                dest.name
            )),
        });
    } else if !dest.routes_known {
        blocked = true;
        checks.push(PortablePreflightCheck {
            status: PreflightStatus::Blocked,
            kind: "runtime".into(),
            label: format!("route inventory unverified on {}", dest.name),
            detail: Some(format!(
                "Update OX on {} so it can verify {}.",
                dest.name,
                target_route.label()
            )),
        });
    } else {
        blocked = true;
        checks.push(PortablePreflightCheck {
            status: PreflightStatus::Blocked,
            kind: "runtime".into(),
            label: format!("missing runtime ({})", target_route.runtime.name()),
            detail: Some(format!(
                "Install {} on {} or hand off to another runtime.",
                target_route.runtime.name(),
                dest.name
            )),
        });
    }

    // 3. Required capabilities (e.g. ios-simulator, docker, gpu) — never assume macOS implies ios-simulator!
    let dest_caps: BTreeSet<String> = dest
        .capabilities
        .iter()
        .filter_map(|c| ox_memory::normalize_capability(c))
        .collect();
    for req_cap in required_capabilities {
        let satisfied = dest_caps.contains(req_cap)
            || (req_cap == "ios-simulator" && dest_caps.contains("simctl"))
            || (req_cap == "antigravity" && dest_caps.contains("agy"));
        if satisfied {
            checks.push(PortablePreflightCheck {
                status: PreflightStatus::Ready,
                kind: "capability".into(),
                label: format!("{req_cap} available"),
                detail: None,
            });
        } else {
            let definitively_missing = dest.capabilities_verified
                || (req_cap == "ios-simulator"
                    && dest
                        .os
                        .as_deref()
                        .is_some_and(|os| !os.eq_ignore_ascii_case("macos")));
            let (label, detail) = if definitively_missing {
                let short = if req_cap == "ios-simulator" {
                    "missing simulator".to_owned()
                } else {
                    format!("missing {req_cap}")
                };
                (
                    short,
                    format!(
                        "Project memory references '{req_cap}', which {} did not report.",
                        dest.name
                    ),
                )
            } else {
                (
                    format!("{req_cap} unknown/unverified"),
                    format!(
                        "Project memory references '{req_cap}', and {} has not reported capability evidence for it.",
                        dest.name
                    ),
                )
            };
            checks.push(PortablePreflightCheck {
                status: PreflightStatus::Warning,
                kind: "capability".into(),
                label,
                detail: Some(detail),
            });
        }
    }

    // 4. Clean target or worktree readiness
    if dirty_files == 0 {
        checks.push(PortablePreflightCheck {
            status: PreflightStatus::Ready,
            kind: "worktree".into(),
            label: "clean target or worktree ready".into(),
            detail: None,
        });
    } else if dest.supports_move || has_checkpoint_or_patch {
        checks.push(PortablePreflightCheck {
            status: PreflightStatus::Ready,
            kind: "worktree".into(),
            label: format!("clean target or worktree ready ({dirty_files} dirty files bundled)"),
            detail: None,
        });
    } else {
        checks.push(PortablePreflightCheck {
            status: PreflightStatus::Warning,
            kind: "worktree".into(),
            label: format!("{dirty_files} uncommitted files not yet committed"),
            detail: Some("Commit or stash changes, or use full session move.".into()),
        });
    }

    // 5. Sensitivity policy check
    if target_route.runtime == Runtime::Antigravity && withheld_sensitive_memories > 0 {
        checks.push(PortablePreflightCheck {
            status: PreflightStatus::Warning,
            kind: "sensitivity".into(),
            label: format!(
                "sensitivity policy check ({withheld_sensitive_memories} local-only withheld)"
            ),
            detail: Some(
                "Local-only memories are never sent to Google Antigravity or remote hosts.".into(),
            ),
        });
    } else if withheld_sensitive_memories > 0 {
        checks.push(PortablePreflightCheck {
            status: PreflightStatus::Warning,
            kind: "sensitivity".into(),
            label: format!(
                "sensitivity policy check ({withheld_sensitive_memories} local-only kept on source)"
            ),
            detail: Some("Local-only and host-scoped memories remain on this host.".into()),
        });
    } else {
        checks.push(PortablePreflightCheck {
            status: PreflightStatus::Ready,
            kind: "sensitivity".into(),
            label: "sensitivity policy check".into(),
            detail: None,
        });
    }

    let can_continue =
        !blocked && (dest.supports_move || dest.has_project) && dest.unavailable_reason.is_none();
    (checks, can_continue)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn select_portable_memories_never_packs_local_only_into_remote_or_export_bundles() {
        let entries = vec![
            MemoryEntry {
                id: "m-pub".into(),
                scope: Scope::Global,
                kind: Kind::Preference,
                sensitivity: Sensitivity::Public,
                text: "Use conventional commits.".into(),
                pin: true,
                ..Default::default()
            },
            MemoryEntry {
                id: "m-priv".into(),
                scope: Scope::Project("github.com/oxstack/ox".into()),
                kind: Kind::Fact,
                sensitivity: Sensitivity::Private,
                text: "Run simulator checks on macOS.".into(),
                applies_to_capability: Some("ios-simulator".into()),
                verified_at: Some(1_700_000_000),
                verified_host: Some("mac-a".into()),
                ..Default::default()
            },
            MemoryEntry {
                id: "m-local".into(),
                scope: Scope::Project("github.com/oxstack/ox".into()),
                kind: Kind::Fact,
                sensitivity: Sensitivity::LocalOnly,
                text: "Secret local GPU calibration path /mnt/nvme0.".into(),
                pin: true,
                ..Default::default()
            },
        ];

        let ctx = FreshnessContext {
            current_host: "linux-a".into(),
            current_capabilities: BTreeSet::from(["linux".into(), "docker".into()]),
            known_host_capabilities: BTreeMap::new(),
            max_age_days: 0,
            now_secs: 1_800_000_000,
        };

        let (included, withheld, stale, req_caps) = select_portable_memories(
            &entries,
            "github.com/oxstack/ox",
            "linux-a",
            Some("linux-b"),
            &Route::CODEX_SUBSCRIPTION,
            &ctx,
        );
        // LocalOnly entry MUST be withheld!
        assert_eq!(withheld, 1);
        assert!(included.iter().all(|m| m.id != "m-local"));
        assert!(included.iter().all(|m| m.sensitivity != "local_only"));
        // And m-priv requires ios-simulator which linux-a lacks, so it is flagged in stale!
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].id, "m-priv");
        assert!(req_caps.contains("ios-simulator"));

        // Destination preflight against a Linux host flags "! missing simulator" and "! sensitivity policy check"
        let dest = PortableTaskDestination {
            id: "linux-b".into(),
            name: "build-server".into(),
            online: true,
            supports_move: true,
            has_project: true,
            os: Some("linux".into()),
            routes: vec![Route::CODEX_SUBSCRIPTION],
            routes_known: true,
            capabilities: vec!["linux".into(), "docker".into(), "codex".into()],
            capabilities_verified: true,
            unavailable_reason: None,
        };
        let (checks, can_continue) = evaluate_portable_preflight(
            Some(&dest),
            &Route::CODEX_SUBSCRIPTION,
            3,
            true,
            withheld,
            &req_caps,
        );
        assert!(can_continue);
        assert!(
            checks.iter().any(
                |c| c.status == PreflightStatus::Ready && c.label.starts_with("repo available")
            )
        );
        assert!(
            checks.iter().any(
                |c| c.status == PreflightStatus::Ready && c.label.contains("runtime installed")
            )
        );
        assert!(
            checks
                .iter()
                .any(|c| c.status == PreflightStatus::Warning && c.label == "missing simulator")
        );
        assert!(checks.iter().any(|c| c.status == PreflightStatus::Warning
            && c.label.starts_with("sensitivity policy check")));

        // Missing `supports_move` (e.g. `supports_session_moves == false` or `may_accept_moves == false`)
        // MUST block readiness cleanly even when `has_project == true`!
        let mut no_move_dest = dest.clone();
        no_move_dest.supports_move = false;
        no_move_dest.unavailable_reason = Some("Destination has not enabled session moves.".into());
        let (no_move_checks, no_move_ready) = evaluate_portable_preflight(
            Some(&no_move_dest),
            &Route::CODEX_SUBSCRIPTION,
            0,
            true,
            0,
            &BTreeSet::new(),
        );
        assert!(!no_move_ready);
        assert!(
            no_move_checks
                .iter()
                .any(|c| c.status == PreflightStatus::Blocked && c.kind == "repo")
        );

        // Mismatched billing route (same runtime Codex, different billing route) MUST block readiness!
        let mismatched_route = Route::codex_api("openai/gpt-5-mini".into());
        let (mismatch_checks, mismatch_ready) = evaluate_portable_preflight(
            Some(&dest),
            &mismatched_route,
            0,
            true,
            0,
            &BTreeSet::new(),
        );
        assert!(!mismatch_ready);
        assert!(
            mismatch_checks
                .iter()
                .any(|c| c.status == PreflightStatus::Blocked && c.kind == "runtime")
        );

        // macOS without reported capability probe evidence must NEVER assume `ios-simulator` is available:
        // it must surface `ios-simulator unknown/unverified`!
        let mac_unprobed = PortableTaskDestination {
            id: "mac-mini".into(),
            name: "mac-mini".into(),
            online: true,
            supports_move: true,
            has_project: true,
            os: Some("macos".into()),
            routes: vec![Route::CODEX_SUBSCRIPTION],
            routes_known: true,
            capabilities: vec!["macos".into(), "codex".into()],
            capabilities_verified: false,
            unavailable_reason: None,
        };
        let (mac_checks, _) = evaluate_portable_preflight(
            Some(&mac_unprobed),
            &Route::CODEX_SUBSCRIPTION,
            0,
            true,
            0,
            &req_caps,
        );
        assert!(
            mac_checks.iter().any(|c| {
                c.status == PreflightStatus::Warning
                    && c.kind == "capability"
                    && c.label.contains("unknown/unverified")
            }),
            "macOS without capability evidence must report unknown/unverified, got: {mac_checks:?}"
        );
    }
}
