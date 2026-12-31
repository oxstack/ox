//! Pure decision-first Mission Control classifier and Fleet-Summary Live Activity
//! formatter shared across Mobile Home and Lock Screen / Dynamic Island helpers.
//!
//! Security boundary (`SECURITY.md` & `test_activity_contract.py`):
//! - Live Activity headlines and counts carry ONLY generic aggregate numbers
//!   (`3 working · 1 needs you · 2 ready`), never thread titles, host names,
//!   prompts, commands, or tokens.

use crate::{host_protocol::Scope, runtime::Route};

/// Aggregate counts across the visible host or paired fleet.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MissionCounts {
    pub working: usize,
    pub needs_you: usize,
    pub ready_for_review: usize,
}

impl MissionCounts {
    /// Header status line for Mobile Mission Control Home:
    /// `"3 working · 1 need you · 2 ready for review"` (singular/plural aware).
    pub fn home_status_line(self) -> String {
        let need_word = if self.needs_you == 1 {
            "needs you"
        } else {
            "need you"
        };
        format!(
            "{} working · {} {} · {} ready for review",
            self.working, self.needs_you, need_word, self.ready_for_review
        )
    }

    /// Generic fleet summary headline for iOS Live Activity Lock Screen & Dynamic Island:
    /// `"3 working · 1 needs you · 2 ready"`. Contains zero session or host identifiers.
    pub fn live_activity_headline(self) -> String {
        let mut parts = Vec::new();
        if self.working > 0 {
            parts.push(format!("{} working", self.working));
        }
        if self.needs_you > 0 {
            let word = if self.needs_you == 1 {
                "needs you"
            } else {
                "need you"
            };
            parts.push(format!("{} {}", self.needs_you, word));
        }
        if self.ready_for_review > 0 {
            parts.push(format!("{} ready", self.ready_for_review));
        }
        if parts.is_empty() {
            "0 working · 0 need you · 0 ready".into()
        } else {
            parts.join(" · ")
        }
    }

    pub fn total_active_or_actionable(self) -> usize {
        self.working + self.needs_you + self.ready_for_review
    }
}

/// Why a card sits in Mission Control's top **NEEDS YOU** band.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NeedsYouKind {
    Approval,
    Question,
    QuotaReset,
    BlockedTerminal,
}

/// Typed diff summary projected onto [`crate::host_protocol::SessionView`] by `Store`
/// and consumed by Mobile Mission Control (`mission_control_model.rs`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MissionDiffSummary {
    pub files: usize,
    pub additions: usize,
    pub deletions: usize,
}

impl MissionDiffSummary {
    pub fn is_non_empty(self) -> bool {
        self.files > 0 || self.additions > 0 || self.deletions > 0
    }

    pub fn format_label(self) -> Option<String> {
        if !self.is_non_empty() {
            return None;
        }
        if self.files > 0 && (self.additions > 0 || self.deletions > 0) {
            let noun = if self.files == 1 { "file" } else { "files" };
            Some(format!(
                "{} {noun} (+{} -{})",
                self.files, self.additions, self.deletions
            ))
        } else if self.additions > 0 || self.deletions > 0 {
            Some(format!("+{} -{}", self.additions, self.deletions))
        } else {
            let noun = if self.files == 1 { "file" } else { "files" };
            Some(format!("{} {noun}", self.files))
        }
    }
}

/// Typed waiting classification projected from pending `Ask` records on `Store`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionWaitingKind {
    Approval,
    Question,
}

/// Typed producer-to-consumer Mission Control projection embedded in `SessionView.detail`.
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SessionMissionProjection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_kind: Option<SessionWaitingKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_summary: Option<MissionDiffSummary>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_screenshots: bool,
}

impl SessionMissionProjection {
    pub fn is_empty(&self) -> bool {
        self.waiting_kind.is_none()
            && !self
                .diff_summary
                .is_some_and(MissionDiffSummary::is_non_empty)
            && !self.has_screenshots
    }

    /// Stamp typed `detail["mission"]` plus backward-compatible `detail["waiting_kind"]`
    /// and `detail["marks"]` fields so mixed-release clients and tests decode cleanly.
    pub fn stamp_into_detail(&self, detail: &mut serde_json::Value) {
        let diff_summary = self.diff_summary.filter(|d| d.is_non_empty());
        if self.waiting_kind.is_none() && diff_summary.is_none() && !self.has_screenshots {
            return;
        }
        let normalized = Self {
            waiting_kind: self.waiting_kind,
            diff_summary,
            has_screenshots: self.has_screenshots,
        };
        detail["mission"] = serde_json::json!(normalized);
        if let Some(kind) = self.waiting_kind {
            detail["waiting_kind"] = serde_json::json!(kind);
        }
        if let Some(diff) = diff_summary {
            detail["marks"]["diff_summary"] = serde_json::json!(diff);
        }
        if self.has_screenshots {
            detail["marks"]["has_screenshots"] = serde_json::Value::Bool(true);
        }
    }

    /// Read the typed Mission Control projection from `SessionView.detail`, falling back
    /// to legacy `waiting_kind` / `marks` fields for older hosts or synthetic fixtures.
    pub fn from_detail(detail: &serde_json::Value) -> Self {
        if let Some(mission) = detail.get("mission")
            && let Ok(mut parsed) = serde_json::from_value::<Self>(mission.clone())
        {
            parsed.diff_summary = parsed.diff_summary.filter(|d| d.is_non_empty());
            if !parsed.has_screenshots {
                parsed.has_screenshots = detail["image_result"].is_object()
                    || detail["marks"]["has_screenshots"] == true;
            }
            return parsed;
        }

        let waiting_kind = match detail["waiting_kind"].as_str() {
            Some("question") => Some(SessionWaitingKind::Question),
            Some("approval") => Some(SessionWaitingKind::Approval),
            _ => None,
        };
        let diff_obj = &detail["marks"]["diff_summary"];
        let files = diff_obj["files"]
            .as_u64()
            .or_else(|| detail["changed_files"].as_u64())
            .unwrap_or(0) as usize;
        let additions = diff_obj["additions"].as_u64().unwrap_or(0) as usize;
        let deletions = diff_obj["deletions"].as_u64().unwrap_or(0) as usize;
        let candidate = MissionDiffSummary {
            files,
            additions,
            deletions,
        };
        let diff_summary = candidate.is_non_empty().then_some(candidate);
        let has_screenshots = detail["marks"]["has_screenshots"] == true
            || diff_obj["screenshots"].as_u64().is_some_and(|n| n > 0)
            || detail["image_result"].is_object();

        Self {
            waiting_kind,
            diff_summary,
            has_screenshots,
        }
    }
}

impl NeedsYouKind {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Approval => "APPROVAL",
            Self::Question => "QUESTION",
            Self::QuotaReset => "QUOTA RESET",
            Self::BlockedTerminal => "TERMINAL",
        }
    }

    pub fn cta_label(self) -> &'static str {
        match self {
            Self::Approval => "Review approval",
            Self::Question => "Answer question",
            Self::QuotaReset => "Open quota resume",
            Self::BlockedTerminal => "Open terminal",
        }
    }
}

/// One actionable **NEEDS YOU** card on Mobile Mission Control Home.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NeedsYouCard {
    pub host_pairing: Option<String>,
    pub host_name: String,
    pub scope: Scope,
    pub thread: String,
    pub title: String,
    pub project_label: Option<String>,
    pub kind: NeedsYouKind,
    pub summary: String,
    pub updated_at: i64,
}

/// One completed **READY FOR REVIEW** card on Mobile Mission Control Home.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadyForReviewCard {
    pub host_pairing: Option<String>,
    pub host_name: String,
    pub scope: Scope,
    pub thread: String,
    pub title: String,
    pub project_label: Option<String>,
    pub is_worker: bool,
    pub unread: bool,
    pub changed_files: usize,
    pub additions: usize,
    pub deletions: usize,
    pub has_screenshots: bool,
    pub updated_at: i64,
}

impl ReadyForReviewCard {
    pub fn diff_pill(&self) -> Option<String> {
        if self.additions > 0 || self.deletions > 0 {
            Some(format!("+{} -{}", self.additions, self.deletions))
        } else if self.changed_files > 0 {
            Some(if self.changed_files == 1 {
                "1 file".into()
            } else {
                format!("{} files", self.changed_files)
            })
        } else {
            None
        }
    }
}

/// One live **WORKING** card on Mobile Mission Control Home.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkingCard {
    pub host_pairing: Option<String>,
    pub host_name: String,
    pub scope: Scope,
    pub thread: String,
    pub title: String,
    pub project_label: Option<String>,
    pub route: Route,
    pub is_worker: bool,
    pub elapsed_label: String,
    pub updated_at: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mission_counts_format_home_and_generic_live_activity_headlines() {
        let counts = MissionCounts {
            working: 3,
            needs_you: 1,
            ready_for_review: 2,
        };
        assert_eq!(
            counts.home_status_line(),
            "3 working · 1 needs you · 2 ready for review"
        );
        assert_eq!(
            counts.live_activity_headline(),
            "3 working · 1 needs you · 2 ready"
        );

        let multi_need = MissionCounts {
            working: 2,
            needs_you: 4,
            ready_for_review: 0,
        };
        assert_eq!(
            multi_need.home_status_line(),
            "2 working · 4 need you · 0 ready for review"
        );
        assert_eq!(
            multi_need.live_activity_headline(),
            "2 working · 4 need you"
        );
    }
}
