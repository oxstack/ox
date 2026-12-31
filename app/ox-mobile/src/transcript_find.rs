//! Search message text already present in the phone's transcript.

use ox_desk_core::{
    session_message,
    transcript::{
        ItemKey, Row, Transcript,
        item::{Item, reasoning_parts},
    },
};
use std::borrow::Cow;

pub(crate) const RESULTS_PER_PAGE: usize = 100;
const PREVIEW_CHARS: usize = 120;

pub(crate) struct Match<'a> {
    pub(crate) key: &'a ItemKey,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) index: usize,
    pub(crate) label: Cow<'static, str>,
    pub(crate) preview: String,
}

pub(crate) fn query(text: &str) -> String {
    text.trim().chars().flat_map(char::to_lowercase).collect()
}

/// Wrap the match index in `direction`, cycling through every match.
pub(crate) fn step(at: usize, len: usize, direction: i32) -> usize {
    if len == 0 {
        return 0;
    }
    ((at as i32 + direction).rem_euclid(len as i32)) as usize
}

pub(crate) fn matches<'a>(
    transcript: &'a Transcript,
    needle: &'a str,
) -> impl Iterator<Item = Match<'a>> + 'a {
    (0..transcript.len())
        .rev()
        .flat_map(move |index| match_row(transcript, index, needle))
}

/// Every match in one row. A tool group holds several items, and each one that
/// contains the needle is its own result, so no matching tool is hidden behind
/// the first one in its group.
pub(crate) fn match_row<'a>(
    transcript: &'a Transcript,
    index: usize,
    needle: &str,
) -> Vec<Match<'a>> {
    let mut found = Vec::new();
    if needle.is_empty() {
        return found;
    }
    let Some(row) = transcript.row(index) else {
        return found;
    };
    let keys: Vec<&ItemKey> = match row {
        Row::Message(key) => vec![key],
        Row::Tools(keys) => keys.iter().collect(),
    };
    for key in keys {
        let Some(entry) = transcript.entry(key) else {
            continue;
        };
        let Some((label, preview)) = match_item(entry, needle) else {
            continue;
        };
        found.push(Match {
            key,
            index,
            label,
            preview,
        });
    }
    found
}

fn match_item(
    entry: &ox_desk_core::transcript::Entry,
    needle: &str,
) -> Option<(Cow<'static, str>, String)> {
    match &entry.item {
        Item::UserMessage { content, source } => {
            let mut parts = content.iter().filter_map(|part| part.text.as_deref());
            if let Some(message) = parts
                .clone()
                .next()
                .and_then(|text| session_message::relay(*source, text))
            {
                let label = message.from_label();
                let result = preview(&message.text, needle).or_else(|| preview(&label, needle))?;
                Some((label.into(), result))
            } else {
                Some(("You".into(), parts.find_map(|part| preview(part, needle))?))
            }
        }
        Item::AgentMessage { text, is_update } => Some((
            if *is_update { "Progress" } else { "Agent" }.into(),
            preview(text, needle)?,
        )),
        Item::Reasoning { summary } => Some((
            "Reasoning summary".into(),
            reasoning_parts(summary).find_map(|part| preview(part, needle))?,
        )),
        Item::Plan { text } => Some(("Plan".into(), preview(text, needle)?)),
        Item::CommandExecution {
            command,
            aggregated_output,
            ..
        } => Some((
            "Command".into(),
            preview(command, needle)
                .or_else(|| {
                    aggregated_output
                        .as_deref()
                        .and_then(|output| preview(output, needle))
                })
                .or_else(|| preview(&entry.output, needle))?,
        )),
        Item::FileChange { changes, .. } => Some((
            "Files".into(),
            changes.iter().find_map(|change| {
                preview(&change.path, needle).or_else(|| preview(&change.diff, needle))
            })?,
        )),
        Item::ToolCall { tool, .. } => Some((
            "Tool".into(),
            preview(tool, needle).or_else(|| preview(&entry.output, needle))?,
        )),
        Item::McpToolCall { server, tool, .. } => Some((
            "Tool".into(),
            preview(tool, needle)
                .or_else(|| preview(server, needle))
                .or_else(|| preview(&entry.output, needle))?,
        )),
        Item::WebSearch { query } => Some(("Web search".into(), preview(query, needle)?)),
        _ => None,
    }
}

fn preview(text: &str, needle: &str) -> Option<String> {
    let lowered: String = text.chars().flat_map(char::to_lowercase).collect();
    let start = lowered.find(needle)?;
    // Use character counts for clipping. Unicode lowercasing can expand one
    // original character into more than one, so map back before slicing.
    let mut lowered_bytes = 0;
    let offset = text
        .chars()
        .take_while(|character| {
            let before = lowered_bytes;
            lowered_bytes += character.to_lowercase().map(char::len_utf8).sum::<usize>();
            before < start && lowered_bytes <= start
        })
        .count();
    let beginning = offset.saturating_sub(PREVIEW_CHARS / 4);
    let mut characters = text.chars().skip(beginning);
    let body: String = characters.by_ref().take(PREVIEW_CHARS).collect();
    let body = body.split_whitespace().collect::<Vec<_>>().join(" ");
    let prefix = if beginning > 0 { "…" } else { "" };
    let suffix = if characters.next().is_some() {
        "…"
    } else {
        ""
    };
    Some(format!("{prefix}{body}{suffix}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_follow_replica_rows_and_include_tool_output() {
        use ox_desk_core::{
            host_protocol::{Cursor, Scope, ScopeState, Server, Timeline, TimelineItem},
            links::LinkEvent,
            runtime::Route,
            store::{Profile, Store},
        };

        let scope = Scope {
            project: "/fixture".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let mut store = Store::remote_client(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: String::new(),
            },
            |_, _| panic!("local transcript search must not send an action"),
        );
        let item = |id: &str, role: &str, text: &str, detail| TimelineItem {
            id: id.into(),
            role: role.into(),
            text: text.into(),
            turn: "turn".into(),
            revision: 1,
            detail,
        };
        store.apply(LinkEvent::Host(Box::new(Server::Snapshot {
            cursor: Cursor {
                epoch: "fixture".into(),
                seq: 1,
            },
            scopes: vec![ScopeState {
                scope,
                connection: "ready".into(),
                capabilities: vec![],
                sessions: vec![],
                asks: vec![],
                transcripts: [(
                    "thread".into(),
                    Timeline {
                        items: vec![
                            item("first", "user", "The first needle", serde_json::json!({
                                "UserMessage": {"content": [{"text": "The first needle"}]},
                            })),
                            item("tools", "tool", "Private tool needle", serde_json::json!({
                                "item": {"ToolCall": {"status": "complete", "tool": "Private tool needle"}},
                            })),
                            item("last", "assistant", "The last needle", serde_json::Value::Null),
                        ],
                        detail: serde_json::Value::Null,
                        ..Default::default()
                    },
                )]
                .into(),
                detail: serde_json::Value::Null,
                synced: Default::default(),
            }],
        })));
        let transcript = store.transcript("thread").unwrap();
        let needle = query("NEEDLE");
        let results: Vec<_> = matches(transcript, &needle)
            .take(RESULTS_PER_PAGE)
            .collect();
        assert_eq!(
            results
                .iter()
                .map(|result| result.key.item.as_str())
                .collect::<Vec<_>>(),
            ["last", "tools", "first"]
        );
        assert_eq!(results[0].label, "Agent");
        assert!(results[0].preview.contains("last needle"));
        // Tool names and their bounded output are searchable now.
        assert_eq!(results[1].label, "Tool");
        assert!(results[1].preview.contains("Private tool needle"));
        assert!(
            matches!(transcript.row(results[1].index), Some(Row::Tools(keys)) if keys.contains(results[1].key))
        );
        assert!(
            matches!(transcript.row(results[0].index), Some(Row::Message(key)) if key == results[0].key)
        );
    }

    #[test]
    fn commands_files_tools_and_web_searches_are_searchable() {
        use ox_desk_core::{
            host_protocol::{Cursor, Scope, ScopeState, Server, Timeline, TimelineItem},
            links::LinkEvent,
            runtime::Route,
            store::{Profile, Store},
        };
        let scope = Scope {
            project: "/fixture".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let mut store = Store::remote_client(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: String::new(),
            },
            |_, _| panic!("local transcript search must not send an action"),
        );
        let item = |id: &str, text: &str, detail| TimelineItem {
            id: id.into(),
            role: "tool".into(),
            text: text.into(),
            turn: "turn".into(),
            revision: 1,
            detail,
        };
        store.apply(LinkEvent::Host(Box::new(Server::Snapshot {
            cursor: Cursor {
                epoch: "fixture".into(),
                seq: 1,
            },
            scopes: vec![ScopeState {
                scope,
                connection: "ready".into(),
                capabilities: vec![],
                sessions: vec![],
                asks: vec![],
                transcripts: [(
                    "thread".into(),
                    Timeline {
                        items: vec![
                            item(
                                "command",
                                "",
                                serde_json::json!({"item": {"CommandExecution": {
                                    "command": "cargo test needle-command",
                                    "status": "completed",
                                    "aggregated_output": "needle-output",
                                    "exit_code": 0
                                }}}),
                            ),
                            item(
                                "file",
                                "",
                                serde_json::json!({"item": {"FileChange": {
                                    "status": "completed",
                                    "changes": [{"path": "src/needle-file.rs", "diff": "+needle-diff"}]
                                }}}),
                            ),
                            item(
                                "mcp",
                                "",
                                serde_json::json!({"item": {"McpToolCall": {
                                    "status": "completed", "server": "docs", "tool": "search_needle"
                                }}}),
                            ),
                            item(
                                "web",
                                "",
                                serde_json::json!({"item": {"WebSearch": {
                                    "query": "needle web"
                                }}}),
                            ),
                        ],
                        ..Timeline::default()
                    },
                )]
                .into(),
                detail: serde_json::Value::Null,
                synced: Default::default(),
            }],
        })));
        let transcript = store.transcript("thread").unwrap();
        let found = |needle: &str| {
            let needle = query(needle);
            matches(transcript, &needle)
                .map(|result| (result.key.item.clone(), result.label.to_string()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            found("needle-command"),
            [("command".into(), "Command".into())]
        );
        assert_eq!(
            found("needle-output"),
            [("command".into(), "Command".into())]
        );
        assert_eq!(found("needle-file"), [("file".into(), "Files".into())]);
        assert_eq!(found("needle-diff"), [("file".into(), "Files".into())]);
        assert_eq!(found("search_needle"), [("mcp".into(), "Tool".into())]);
        assert_eq!(found("needle web"), [("web".into(), "Web search".into())]);
    }

    #[test]
    fn every_matching_tool_in_a_group_is_returned() {
        use ox_desk_core::{
            host_protocol::{Cursor, Scope, ScopeState, Server, Timeline, TimelineItem},
            links::LinkEvent,
            runtime::Route,
            store::{Profile, Store},
        };

        let scope = Scope {
            project: "/fixture".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let mut store = Store::remote_client(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: String::new(),
            },
            |_, _| panic!("local transcript search must not send an action"),
        );
        let tool = |id: &str, needle: &str| TimelineItem {
            id: id.into(),
            role: "tool".into(),
            text: String::new(),
            turn: "turn".into(),
            revision: 1,
            detail: serde_json::json!({"item": {"ToolCall": {
                "status": "complete", "tool": format!("run {needle}")
            }}}),
        };
        store.apply(LinkEvent::Host(Box::new(Server::Snapshot {
            cursor: Cursor {
                epoch: "fixture".into(),
                seq: 1,
            },
            scopes: vec![ScopeState {
                scope,
                connection: "ready".into(),
                capabilities: vec![],
                sessions: vec![],
                asks: vec![],
                transcripts: [(
                    "thread".into(),
                    Timeline {
                        items: vec![
                            tool("first-tool", "needle-one"),
                            tool("second-tool", "needle-two"),
                        ],
                        ..Timeline::default()
                    },
                )]
                .into(),
                detail: serde_json::Value::Null,
                synced: Default::default(),
            }],
        })));
        let transcript = store.transcript("thread").unwrap();
        let needle = query("needle");
        let results: Vec<_> = matches(transcript, &needle).collect();
        assert_eq!(
            results
                .iter()
                .map(|found| found.key.item.clone())
                .collect::<Vec<_>>(),
            ["first-tool", "second-tool"]
        );
        // Both live inside one tool group, and both are reported.
        let index = results[0].index;
        assert_eq!(results[1].index, index);
        assert!(matches!(transcript.row(index), Some(Row::Tools(keys)) if keys.len() == 2));
    }

    #[test]
    fn a_pasted_excerpt_matches_only_when_its_full_text_is_present() {
        let excerpt = format!("{} Final sentence", "A longer sentence. ".repeat(20));
        let needle = query(&excerpt);
        assert!(preview(&excerpt, &needle).is_some());
        assert!(preview(excerpt.strip_suffix(" sentence").unwrap(), &needle).is_none());
    }

    #[test]
    fn previews_preserve_context_around_a_unicode_match() {
        let text = format!("{}\n{}  café notes", "x".repeat(200), "İ".repeat(50));
        let shown = preview(&text, &query("  CAFÉ ")).unwrap();
        assert!(shown.starts_with('…'));
        assert!(shown.contains("café notes"));
        assert_eq!(preview("different", &query("missing")), None);
        assert!(query("    ").is_empty());
    }

    #[test]
    fn stepping_wraps_both_ways() {
        assert_eq!(step(0, 3, 1), 1);
        assert_eq!(step(2, 3, 1), 0);
        assert_eq!(step(0, 3, -1), 2);
        assert_eq!(step(0, 0, 1), 0);
    }
}
