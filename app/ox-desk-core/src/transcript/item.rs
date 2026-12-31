//! Data displayed by a transcript, independent of the CLI that produced it.
use crate::session_message::{self, Source};
use serde::Deserialize;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, serde::Serialize)]
pub struct Content {
    pub text: Option<String>,
    pub path: Option<String>,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
pub struct FileChange {
    pub path: String,
    #[serde(deserialize_with = "patch_text")]
    pub diff: std::sync::Arc<str>,
    #[serde(skip)]
    stats: std::sync::OnceLock<(usize, usize)>,
}

impl PartialEq for FileChange {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path && self.diff == other.diff
    }
}

impl Eq for FileChange {}

impl FileChange {
    pub fn new(path: impl Into<String>, diff: impl Into<std::sync::Arc<str>>) -> Self {
        Self {
            path: path.into(),
            diff: diff.into(),
            stats: std::sync::OnceLock::new(),
        }
    }

    /// Cached `(added, removed)` line counts for this patch's diff.
    pub fn diff_stats(&self) -> (usize, usize) {
        *self.stats.get_or_init(|| diff_line_counts(&self.diff))
    }
}

/// Added and removed line counts for a single diff text.
pub fn diff_line_counts(diff: &str) -> (usize, usize) {
    let (mut added, mut removed) = (0, 0);
    for line in diff.lines() {
        if line.starts_with('+') && !line.starts_with("+++") {
            added += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            removed += 1;
        }
    }
    (added, removed)
}

/// Summed `(added, removed)` line counts across file changes using each change's cached stats.
pub fn changes_diff_stats<'a>(changes: impl IntoIterator<Item = &'a FileChange>) -> (usize, usize) {
    changes
        .into_iter()
        .fold((0, 0), |(added, removed), change| {
            let (a, r) = change.diff_stats();
            (added + a, removed + r)
        })
}

fn patch_text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<std::sync::Arc<str>, D::Error> {
    String::deserialize(d).map(Into::into)
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Item {
    UserMessage {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<Source>,
        content: Vec<Content>,
    },
    AgentMessage {
        text: String,
        is_update: bool,
    },
    Reasoning {
        summary: Vec<String>,
    },
    CommandExecution {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<std::path::PathBuf>,
        command: String,
        status: String,
        aggregated_output: Option<String>,
        exit_code: Option<i32>,
    },
    FileChange {
        status: String,
        changes: Vec<FileChange>,
    },
    AgentOperation {
        tool: String,
        status: String,
        sender_thread_id: String,
        receiver_thread_ids: Vec<String>,
    },
    McpToolCall {
        status: String,
        server: String,
        tool: String,
    },
    ToolCall {
        status: String,
        tool: String,
    },
    WebSearch {
        query: String,
    },
    Plan {
        text: String,
    },
    Unknown {
        kind: String,
        status: String,
    },
}

impl Item {
    pub(crate) fn is_blank_reasoning(&self) -> bool {
        matches!(self, Self::Reasoning { summary } if reasoning_parts(summary).next().is_none())
    }

    pub(crate) fn user_prompt_line(&self) -> Option<&str> {
        let Self::UserMessage { content, source } = self else {
            return None;
        };
        match source {
            Some(Source::Worker | Source::Peer | Source::Parent) => return None,
            None if session_message::relay(None, &joined_text(content)).is_some() => return None,
            _ => {}
        }
        content
            .iter()
            .filter_map(|part| part.text.as_deref())
            .find_map(first_line)
    }
}

pub(crate) fn joined_text(content: &[Content]) -> String {
    content
        .iter()
        .filter_map(|part| part.text.as_deref())
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn reasoning_parts(summary: &[String]) -> impl Iterator<Item = &str> {
    summary.iter().filter_map(|part| nonblank(part))
}

pub(crate) fn first_line(text: &str) -> Option<&str> {
    text.lines().find_map(nonblank)
}
pub(crate) fn nonblank(text: &str) -> Option<&str> {
    let text = text.trim();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::{FileChange, changes_diff_stats, diff_line_counts};

    #[test]
    fn sidebar_skips_arrivals_but_keeps_tasks_and_person_prompts() {
        use super::{Content, Item, Source};
        let input = |source| Item::UserMessage {
            source,
            content: vec![Content {
                text: Some("OX worker #7: failed (update 3).".into()),
                path: None,
            }],
        };
        for source in [
            None,
            Some(Source::Worker),
            Some(Source::Peer),
            Some(Source::Parent),
        ] {
            assert_eq!(input(source).user_prompt_line(), None);
        }
        for source in [Source::Person, Source::Assignment, Source::Routine] {
            assert_eq!(
                input(Some(source)).user_prompt_line(),
                Some("OX worker #7: failed (update 3).")
            );
        }
        let peer = Item::UserMessage {
            source: None,
            content: [
                "OX session message from CLI #1",
                crate::session_message::GUIDANCE,
                "",
                r#"{"from":"CLI","to":"OX","text":"hello"}"#,
            ]
            .into_iter()
            .map(|text| Content {
                text: Some(text.into()),
                path: None,
            })
            .collect(),
        };
        assert_eq!(peer.user_prompt_line(), None);
    }

    #[test]
    fn file_change_caches_diff_stats_and_ignores_cache_in_equality() {
        let diff = "--- a/x.rs\n+++ b/x.rs\n@@ -1,2 +1,3 @@\n-old\n+new\n+more\n ctx\n";
        let a = FileChange::new("x.rs", diff);
        let b = FileChange::new("x.rs", diff);
        assert_eq!(a, b);
        assert_eq!(a.diff_stats(), (2, 1));
        // Equality compares only path and diff, not cache initialization state.
        assert_eq!(a, b);
        assert_eq!(b.diff_stats(), (2, 1));
        let cloned = a.clone();
        assert_eq!(cloned.diff_stats(), (2, 1));
        assert_eq!(diff_line_counts("+a\n-b\n--- c\n+++ d\n"), (1, 1));
        let second = FileChange::new("y.rs", "+only_added\n");
        assert_eq!(changes_diff_stats([&a, &second]), (3, 1));
    }
}
