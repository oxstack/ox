//! Derived full-text transcript search wire models shared across host and UI clients.
use crate::host_protocol::Scope;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Negotiated wire capability advertised in `Server::Hello` and `Client::Capabilities`.
pub const CAPABILITY: &str = "transcript_search";

pub const DEFAULT_LIMIT: usize = 20;
pub const MAX_LIMIT: usize = 50;
pub const MAX_QUERY_BYTES: usize = 512;

/// Valid UTF-8 byte range `[start, end)` inside [`TranscriptSearchHit::snippet`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TranscriptHighlightSpan {
    pub start: usize,
    pub end: usize,
}

/// One ranked full-text transcript search result from `ox-host`'s derived cache index.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TranscriptSearchHit {
    pub scope: Scope,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub worker: bool,
    pub title: String,
    pub snippet: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub highlights: Vec<TranscriptHighlightSpan>,
    #[serde(default)]
    pub updated_at: i64,
    /// Integer thousandths of the hybrid BM25 + trigram score.
    #[serde(default)]
    pub score_millis: u32,
}

/// Query parameters for `Client::SearchTranscripts`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TranscriptSearchQuery {
    pub query: String,
    /// Restrict hits to sessions whose workspace lies within `project` (or its defined project folders / worktrees).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<PathBuf>,
    /// Optional exact scope filter (`project` + `route`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<Scope>,
    /// Search across all known projects on the host (used by global host search).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_all_projects: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

impl TranscriptSearchQuery {
    pub fn is_valid(&self) -> bool {
        let trimmed = self.query.trim();
        !trimmed.is_empty()
            && trimmed.len() <= MAX_QUERY_BYTES
            && !trimmed.chars().any(char::is_control)
            && self.project.as_ref().is_none_or(|p| p.is_absolute())
            && self.scope.as_ref().is_none_or(|s| s.project.is_absolute())
            && self.limit.is_none_or(|l| (1..=MAX_LIMIT).contains(&l))
            && (self.include_all_projects || self.project.is_some() || self.scope.is_some())
    }

    pub fn normalized_limit(&self) -> usize {
        self.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)
    }
}
