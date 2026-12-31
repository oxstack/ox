//! Private, read-only questions outside the parent transcript.
use crate::{host_protocol::GitDiffScope, review_guide::ReviewGuide, runtime::Route};
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum SideChatAnchor {
    Message {
        turn_id: String,
        excerpt: String,
    },
    DiffHunk {
        scope: GitDiffScope,
        file: String,
        line_start: usize,
        line_end: usize,
        hunk_header: String,
        excerpt: String,
    },
    GuideStep {
        guide_id: String,
        step_index: usize,
        title: String,
        excerpt: String,
    },
    General,
}
impl SideChatAnchor {
    pub fn label(&self) -> String {
        match self {
            Self::General => "Current conversation".into(),
            Self::Message { excerpt, .. } => {
                format!("Message · {}", excerpt.lines().next().unwrap_or_default())
            }
            Self::DiffHunk {
                file, line_start, ..
            } => format!("{file}:{line_start}"),
            Self::GuideStep {
                step_index, title, ..
            } => format!("Step {step_index} · {title}"),
        }
    }
    pub fn step(guide: &ReviewGuide, step: &crate::review_guide::ReviewGuideStep) -> Self {
        Self::GuideStep {
            guide_id: guide.id.clone(),
            step_index: step.index,
            title: step.title.clone(),
            excerpt: format!(
                "{}:{} {}\n{}",
                step.file, step.line_start, step.hunk_header, step.explanation
            ),
        }
    }
    pub fn hunk(scope: GitDiffScope, file: String, excerpt: String) -> Self {
        let hunk_header = excerpt.lines().next().unwrap_or_default().to_owned();
        let line_start = crate::review_guide::hunk_start(&hunk_header);
        let line_end = line_start.saturating_add(
            excerpt
                .lines()
                .skip(1)
                .filter(|l| !l.starts_with('-'))
                .count()
                .saturating_sub(1),
        );
        Self::DiffHunk {
            scope,
            file,
            line_start,
            line_end,
            hunk_header,
            excerpt,
        }
    }
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SideChatMessage {
    pub assistant: bool,
    pub route: Route,
    #[serde(default)]
    pub model: Option<String>,
    pub text: String,
}
impl SideChatMessage {
    pub fn source(&self) -> String {
        format!(
            "{} {}",
            self.route.label(),
            self.model.as_deref().unwrap_or_default()
        )
        .trim()
        .into()
    }
    pub fn chip(&self) -> crate::mentions::ComposerContext {
        crate::mentions::ComposerContext::SideChatAnswer {
            source: self.source(),
            excerpt: self.text.clone(),
            note: None,
        }
    }
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum SideChatStatus {
    Ready,
    Generating,
    Failed,
    Cancelled,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SideChatSession {
    pub id: String,
    pub anchor: SideChatAnchor,
    pub status: SideChatStatus,
    #[serde(default)]
    pub messages: Vec<SideChatMessage>,
    #[serde(default)]
    pub error: Option<String>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SideChatRequest {
    #[serde(default)]
    pub session_id: Option<String>,
    pub anchor: SideChatAnchor,
    pub question: String,
    #[serde(default)]
    pub route: Option<Route>,
    #[serde(default)]
    pub model: Option<String>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum ReviewResult {
    Guide(ReviewGuide),
    Chat(SideChatSession),
}
