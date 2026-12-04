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
    pub(crate) index: usize,
    pub(crate) label: Cow<'static, str>,
    pub(crate) preview: String,
}

pub(crate) fn query(text: &str) -> String {
    text.trim().chars().flat_map(char::to_lowercase).collect()
}

pub(crate) fn matches<'a>(
    transcript: &'a Transcript,
    needle: &'a str,
) -> impl Iterator<Item = Match<'a>> + 'a {
    (0..transcript.len())
        .rev()
        .filter_map(move |index| match_row(transcript, index, needle))
}

pub(crate) fn match_row<'a>(
    transcript: &'a Transcript,
    index: usize,
    needle: &str,
) -> Option<Match<'a>> {
    if needle.is_empty() {
        return None;
    }
    let Row::Message(key) = transcript.row(index)? else {
        return None;
    };
    let (label, preview) = match &transcript.entry(key)?.item {
        Item::UserMessage { content } => {
            let mut parts = content.iter().filter_map(|part| part.text.as_deref());
            if let Some(message) = parts.clone().next().and_then(session_message::received) {
                (message.from_label().into(), preview(&message.text, needle)?)
            } else {
                ("You".into(), parts.find_map(|part| preview(part, needle))?)
            }
        }
        Item::AgentMessage { text, is_update } => (
            if *is_update { "Progress" } else { "Agent" }.into(),
            preview(text, needle)?,
        ),
        Item::Reasoning { summary } => (
            "Reasoning summary".into(),
            reasoning_parts(summary).find_map(|part| preview(part, needle))?,
        ),
        Item::Plan { text } => ("Plan".into(), preview(text, needle)?),
        _ => return None,
    };
    Some(Match {
        key,
        index,
        label,
        preview,
    })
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
    fn results_follow_replica_rows_and_exclude_tool_output() {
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
            ["last", "first"]
        );
        assert_eq!(results[0].label, "Agent");
        assert!(results[0].preview.contains("last needle"));
        assert!(
            matches!(transcript.row(results[0].index), Some(Row::Message(key)) if key == results[0].key)
        );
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
}
