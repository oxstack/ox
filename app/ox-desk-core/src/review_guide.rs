//! A guide describes one immutable diff. Never identify a patch by its path alone.
use crate::{
    host_protocol::{GitDiffScope, GitDiffView},
    runtime::Route,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub fn limit(name: &str, default: usize) -> usize {
    match std::env::var(name)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
    {
        0 => usize::MAX,
        n => n,
    }
}
pub fn bounded(text: &str, name: &str, default: usize) -> String {
    text[..text.floor_char_boundary(limit(name, default).min(text.len()))].to_owned()
}
pub fn snapshot_fingerprint(scope: &GitDiffScope, view: &GitDiffView) -> String {
    let mut hash = Sha256::new();
    serde_json::to_writer(
        &mut hash,
        &(
            scope,
            &view.snapshot_refs,
            &view.source_label,
            &view.checkout_root,
            &view.resolved_base,
            &view.head_label,
            &view.selected_worker,
            &view.error,
            view.truncated,
            view.omitted_files,
        ),
    )
    .unwrap();
    for file in &view.files {
        serde_json::to_writer(
            &mut hash,
            &(
                &file.path,
                &file.status,
                &file.summary,
                file.diff.replace("\r\n", "\n"),
            ),
        )
        .unwrap();
    }
    format!("{:x}", hash.finalize())
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReviewGuideRequest {
    #[serde(default)]
    pub recorded_turn: bool,
    pub scope: GitDiffScope,
    #[serde(default)]
    pub route: Option<Route>,
    #[serde(default)]
    pub model: Option<String>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReviewGuide {
    pub id: String,
    pub request: ReviewGuideRequest,
    pub snapshot_fingerprint: String,
    pub status: ReviewGuideStatus,
    #[serde(default)]
    pub stale: bool,
    #[serde(default)]
    pub steps: Vec<ReviewGuideStep>,
    #[serde(default)]
    pub error: Option<String>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum ReviewGuideStatus {
    Generating,
    Ready,
    Failed,
    Cancelled,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum RiskLevel {
    #[serde(alias = "low")]
    Low,
    #[serde(alias = "medium", alias = "Med")]
    Medium,
    #[serde(alias = "high")]
    High,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReviewGuideRisk {
    pub level: RiskLevel,
    #[serde(default)]
    pub note: String,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReviewGuideStep {
    #[serde(default)]
    pub index: usize,
    pub title: String,
    pub explanation: String,
    pub file: String,
    pub line_start: usize,
    #[serde(default)]
    pub line_end: usize,
    #[serde(default)]
    pub hunk_header: String,
    #[serde(default)]
    pub risk: Option<ReviewGuideRisk>,
}
impl ReviewGuideStep {
    pub fn risk_label(&self) -> Option<&'static str> {
        Some(match self.risk.as_ref()?.level {
            RiskLevel::Low => "Low",
            RiskLevel::Medium => "Med",
            RiskLevel::High => "High",
        })
    }
    pub fn offset(&self, diff: &str) -> usize {
        let mut best = 0;
        for (i, line) in diff
            .lines()
            .enumerate()
            .filter(|(_, l)| l.starts_with("@@"))
        {
            if line.trim() == self.hunk_header.trim() {
                return i;
            }
            if hunk_start(line) <= self.line_start {
                best = i
            }
        }
        best
    }
}
pub fn hunk_start(line: &str) -> usize {
    line.split_whitespace()
        .nth(2)
        .and_then(|s| s.strip_prefix('+'))
        .and_then(|s| s.split(',').next()?.parse().ok())
        .unwrap_or(1)
}
pub fn parse_review_guide_output(text: &str) -> Result<Vec<ReviewGuideStep>, String> {
    let text = bounded(text, "OX_REVIEW_GUIDE_OUTPUT_BYTES", 512 * 1024);
    let invalid = "Expected a JSON array of review steps";
    fn steps(mut value: serde_json::Value) -> Option<Vec<ReviewGuideStep>> {
        if value.is_object() {
            value = value["steps"].take();
        }
        serde_json::from_value::<Vec<ReviewGuideStep>>(value)
            .ok()
            .filter(|v| !v.is_empty())
    }
    let parse = |raw: &str| serde_json::from_str(raw.trim()).ok().and_then(steps);
    let attempts = limit("OX_REVIEW_GUIDE_PARSE_ATTEMPTS", 16);
    let values = parse(&text)
        .or_else(|| {
            text.split("```")
                .skip(1)
                .step_by(2)
                .take(attempts)
                .find_map(|block| parse(block.strip_prefix("json").unwrap_or(block)))
        })
        .or_else(|| {
            text.match_indices(['[', '{'])
                .take(attempts)
                .find_map(|(i, _)| {
                    serde_json::Deserializer::from_str(&text[i..])
                        .into_iter()
                        .next()?
                        .ok()
                        .and_then(steps)
                })
        })
        .ok_or(invalid)?;
    let mut steps = Vec::new();
    for mut step in values.into_iter().take(limit("OX_REVIEW_GUIDE_STEPS", 32)) {
        let path = &step.file;
        if path.is_empty()
            || path.starts_with(['/', '\\'])
            || path.contains(':')
            || path.chars().any(char::is_control)
            || path
                .split(['/', '\\'])
                .any(|p| matches!(p, ".." | "." | ""))
            || step.title.trim().is_empty()
            || step.explanation.trim().is_empty()
        {
            return Err("Invalid review step or relative file path".into());
        }
        step.index = steps.len() + 1;
        step.line_end = step.line_end.max(step.line_start);
        steps.push(step);
    }
    if steps.is_empty() {
        return Err(invalid.into());
    }
    Ok(steps)
}

pub fn recorded_view(
    review: &crate::transcript::review::TurnReview,
    project: &std::path::Path,
) -> GitDiffView {
    GitDiffView {
        source_label: "Recorded turn".into(),
        files: review
            .file_groups()
            .into_iter()
            .map(|(path, _)| crate::host_protocol::GitDiffFile {
                path: std::path::Path::new(path)
                    .strip_prefix(project)
                    .unwrap_or_else(|_| std::path::Path::new(path))
                    .to_string_lossy()
                    .into_owned(),
                diff: review.file_patch(path),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parsed_steps_are_ordered_and_confined() {
        let raw = r#"[{"file":"a.rs","line_start":5,"title":"Foo","explanation":"Bar","risk":{"level":"High","note":"IO"}}]"#;
        for text in [
            raw.to_owned(),
            format!("Reviewing files [1] and [2]:\n{raw}"),
            format!("Here\n```json\n{{\"steps\":{raw}}}\n```"),
        ] {
            let s = parse_review_guide_output(&text).unwrap();
            assert_eq!(
                (s[0].index, s[0].line_end, s[0].risk_label()),
                (1, 5, Some("High"))
            );
        }
        for path in ["../b", "/root", "a/../b", r"C:\\b", r"..\\b"] {
            assert!(parse_review_guide_output(&raw.replace("a.rs", path)).is_err())
        }
    }
    #[test]
    fn diff_and_identity_both_matter() {
        let scope = GitDiffScope::Uncommitted;
        let mut v = GitDiffView::default();
        v.files.push(crate::host_protocol::GitDiffFile {
            diff: "+a\r\n".into(),
            ..Default::default()
        });
        let id = snapshot_fingerprint(&scope, &v);
        v.files[0].diff = "+a\n".into();
        assert_eq!(id, snapshot_fingerprint(&scope, &v));
        assert_ne!(
            id,
            snapshot_fingerprint(&GitDiffScope::Branch { base: None }, &v)
        );
        v.head_label = Some("new".into());
        assert_ne!(id, snapshot_fingerprint(&scope, &v));
        v.head_label = None;
        v.files[0].diff.push(' ');
        assert_ne!(id, snapshot_fingerprint(&scope, &v));
    }
}
