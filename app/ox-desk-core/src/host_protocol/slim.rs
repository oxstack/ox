//! The [`SLIM_ITEMS_VERSION`] form of timeline items: each item's content is sent once.
//!
//! The full form repeats a tool's content: `text` is the command and its output (or
//! the tool's label), which `detail.item` holds again, and a command's
//! `detail.output` is usually its `aggregated_output` once more. User and thinking
//! items repeat their `detail` in `text`. Such an item is sent with `text` empty and, when it equals the
//! aggregated output, without `detail.output`. [`TimelineItem::restore`] rebuilds both.
//! Replies, plans and every other `text` are sent as they are.
//!
//! A whole timeline goes out as a recent page bounded by item count and size.
//! `Timeline::hidden` says how many items the host holds before it.
use super::{Change, Timeline, TimelineItem};
use serde_json::Value;

/// From this version timeline items go out in the slim form described in this module,
/// and whole timelines as their tail.
pub const SLIM_ITEMS_VERSION: u32 = 11;

const COMMAND: &str = "CommandExecution";
const AGGREGATED_OUTPUT: &str = "aggregated_output";

impl TimelineItem {
    /// `text` as the host builds it from `detail`, for a role whose `text` repeats
    /// its detail. `None` when this item's text cannot be rebuilt from it.
    fn derived_text(&self) -> Option<String> {
        let d = &self.detail;
        match self.role.as_str() {
            "tool" => {
                let item = d.get("item")?.as_object()?;
                let (kind, fields) = item.iter().next().filter(|_| item.len() == 1)?;
                let field = |name: &str| fields.get(name).and_then(Value::as_str);
                Some(match kind.as_str() {
                    COMMAND => {
                        let output = match fields.get(AGGREGATED_OUTPUT)? {
                            Value::String(output) => output.as_str(),
                            Value::Null => d.get("output")?.as_str()?,
                            _ => return None,
                        };
                        format!("{}\n{output}", field("command")?)
                    }
                    "FileChange" => "File changes".into(),
                    "AgentOperation" | "ToolCall" | "McpToolCall" => field("tool")?.into(),
                    "WebSearch" => field("query")?.into(),
                    "Unknown" => field("kind")?.into(),
                    _ => return None,
                })
            }
            "user" => {
                let content = d.get("UserMessage")?.get("content")?.as_array()?;
                let mut parts = Vec::with_capacity(content.len());
                for part in content {
                    let text = match (part.get("text"), part.get("path")) {
                        (Some(Value::String(text)), _) => Some(text.as_str()),
                        (None | Some(Value::Null), Some(Value::String(path))) => {
                            Some(path.as_str())
                        }
                        (None | Some(Value::Null), None | Some(Value::Null)) => None,
                        _ => return None,
                    };
                    parts.extend(text);
                }
                Some(parts.join("\n"))
            }
            "thinking" => {
                let summary = d.get("Reasoning")?.get("summary")?.as_array()?;
                let parts = summary
                    .iter()
                    .map(Value::as_str)
                    .collect::<Option<Vec<_>>>()?;
                Some(parts.join("\n"))
            }
            _ => None,
        }
    }

    /// A command's aggregated output, when `detail.output` holds the same text.
    fn output_is_aggregated(&self) -> bool {
        self.role == "tool"
            && self.detail["item"][COMMAND][AGGREGATED_OUTPUT]
                .as_str()
                .is_some_and(|aggregated| self.detail["output"].as_str() == Some(aggregated))
    }

    /// Drop what [`restore`](Self::restore) can rebuild. Only content that is exactly
    /// what the host would derive is dropped, so restoring gives back this item.
    pub fn slim(&mut self) {
        if !self.text.is_empty() && self.derived_text().as_deref() == Some(self.text.as_str()) {
            self.text.clear();
        }
        if self.output_is_aggregated()
            && let Value::Object(detail) = &mut self.detail
        {
            detail.remove("output");
        }
    }

    /// Put back a command's `detail.output` that [`slim`](Self::slim) left out. A
    /// replica needs only this: it reads `text` of replies and plans alone.
    pub fn restore_output(&mut self) {
        if self.role != "tool" {
            return;
        }
        let Value::Object(detail) = &mut self.detail else {
            return;
        };
        if detail.contains_key("output") {
            return;
        }
        if let Some(Value::String(aggregated)) = detail
            .get("item")
            .and_then(|item| item.get(COMMAND))
            .and_then(|command| command.get(AGGREGATED_OUTPUT))
        {
            let output = Value::String(aggregated.clone());
            detail.insert("output".into(), output);
        }
    }

    /// The full form of a slim item. An item already in the full form is unchanged.
    pub fn restore(&mut self) {
        self.restore_output();
        if self.text.is_empty()
            && let Some(text) = self.derived_text()
        {
            self.text = text;
        }
    }
}

/// How many of a thread's last items a client is sent at once: when it opens the
/// thread, after the host replaced the thread's history, and per page of older items.
pub const TAIL_ITEMS: usize = 100;

// Give the first paint a small transfer. Earlier pages can carry more because
// the reader already has a conversation on screen.
const FIRST_PAGE_BYTES: usize = 32 * 1024;
const OLDER_PAGE_BYTES: usize = 512 * 1024;

/// The slim form of the last page of `timeline`, with `hidden` counting the
/// items before it.
pub fn tail(timeline: &Timeline) -> Timeline {
    let start = page_start(&timeline.items, FIRST_PAGE_BYTES);
    Timeline {
        items: slim_items(&timeline.items[start..]),
        detail: timeline.detail.clone(),
        hidden: timeline.hidden + start,
        synced: Default::default(),
    }
}

/// The page of up to [`TAIL_ITEMS`] items of `timeline` before the item `turn`/`id`,
/// slim, and how many items come before the page. `None` when the item is not there.
pub fn page_before(
    timeline: &Timeline,
    turn: &str,
    id: &str,
) -> Option<(Vec<TimelineItem>, usize)> {
    let end = timeline
        .items
        .iter()
        .rposition(|item| item.turn == turn && item.id == id)?;
    let start = page_start(&timeline.items[..end], OLDER_PAGE_BYTES);
    Some((
        slim_items(&timeline.items[start..end]),
        timeline.hidden + start,
    ))
}

/// Use the in-memory payload size as a cheap estimate before copying or
/// serializing it. Strings contribute their length without scanning their
/// contents. Keep an oversized newest row whole and leave room for nearby
/// small items, such as the question immediately before a long reply.
fn page_start(items: &[TimelineItem], mut budget: usize) -> usize {
    let Some((newest, earlier)) = items.split_last() else {
        return 0;
    };
    let newest_size = item_size(newest);
    if newest_size <= budget {
        budget -= newest_size;
    }
    let mut start = earlier.len();
    for item in earlier.iter().rev().take(TAIL_ITEMS - 1) {
        let size = item_size(item);
        if size > budget {
            break;
        }
        budget -= size;
        start -= 1;
    }
    start
}

fn item_size(item: &TimelineItem) -> usize {
    item.turn.len() + item.id.len() + item.role.len() + item.text.len() + value_size(&item.detail)
}

fn value_size(value: &Value) -> usize {
    match value {
        Value::String(text) => text.len() + 2,
        Value::Array(entries) => {
            2 + entries
                .iter()
                .map(|entry| 1 + value_size(entry))
                .sum::<usize>()
        }
        Value::Object(fields) => {
            2 + fields
                .iter()
                .map(|(key, value)| key.len() + 4 + value_size(value))
                .sum::<usize>()
        }
        Value::Number(_) => 16,
        Value::Bool(_) | Value::Null => 5,
    }
}

fn slim_items(items: &[TimelineItem]) -> Vec<TimelineItem> {
    items
        .iter()
        .cloned()
        .map(|mut item| {
            item.slim();
            item
        })
        .collect()
}

/// What goes on the wire for `change`: slim items, and the tail of a whole timeline.
pub fn wire(change: &mut Change) {
    match change {
        Change::Transcript { timeline, .. } => {
            let start = page_start(&timeline.items, FIRST_PAGE_BYTES);
            timeline.hidden += start;
            timeline.items.drain(..start);
            timeline.items.iter_mut().for_each(TimelineItem::slim);
            timeline.synced = Default::default();
        }
        Change::Items { items, .. }
        | Change::Revised { items, .. }
        | Change::Earlier { items, .. }
        | Change::Older { items, .. } => items.iter_mut().for_each(TimelineItem::slim),
        _ => (),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_tool_heavy_thread_opens_with_a_small_fresh_page_and_keeps_every_older_item() {
        let command = "make";
        let output = "command output\n".repeat(4096);
        let items = (0..100)
            .map(|n| TimelineItem {
                turn: "turn".into(),
                id: format!("tool-{n}"),
                role: "tool".into(),
                text: format!("{command}\n{output}"),
                revision: 1,
                detail: json!({
                    "item": {"CommandExecution": {
                        "command": command, "status": "completed", "aggregated_output": output,
                    }},
                    "output": output,
                }),
            })
            .chain((0..10).map(|n| TimelineItem {
                turn: "turn".into(),
                id: format!("reply-{n}"),
                role: "assistant".into(),
                text: format!("Latest update {n}"),
                revision: 1,
                detail: json!({"update": true}),
            }))
            .collect();
        let mut timeline = Timeline {
            items,
            detail: json!({"active": "turn", "ready": true, "reviews": {"order": [], "turns": {}}}),
            ..Default::default()
        };
        let first_open = tail(&timeline);
        let latest = timeline.items.last_mut().unwrap();
        latest.text.push_str(" with new output");
        latest.revision += 1;

        let previous_page = Timeline {
            items: slim_items(&timeline.items[timeline.items.len() - TAIL_ITEMS..]),
            detail: timeline.detail.clone(),
            hidden: timeline.items.len() - TAIL_ITEMS,
            ..Default::default()
        };
        let reopened = tail(&timeline);
        assert_eq!(reopened.items.len(), 10);
        assert_ne!(reopened.items.last(), first_open.items.last());
        assert_eq!(reopened.items.last(), timeline.items.last());
        assert_eq!(reopened.detail, timeline.detail);
        let previous_bytes = serde_json::to_vec(&previous_page).unwrap().len();
        let open_bytes = serde_json::to_vec(&reopened).unwrap().len();
        assert!(
            open_bytes * 100 < previous_bytes,
            "{open_bytes} of {previous_bytes} bytes"
        );

        let mut change = Change::Transcript {
            thread: "lead".into(),
            timeline: timeline.clone(),
        };
        wire(&mut change);
        assert!(matches!(change, Change::Transcript { timeline: sent, .. } if sent == reopened));

        let mut page = reopened;
        while page.hidden > 0 {
            let first = page.items.first().unwrap();
            let (mut earlier, hidden) = page_before(&timeline, &first.turn, &first.id).unwrap();
            assert_eq!(hidden + earlier.len(), page.hidden);
            assert!(hidden < page.hidden);
            earlier.iter_mut().for_each(TimelineItem::restore);
            earlier.append(&mut page.items);
            page.items = earlier;
            page.hidden = hidden;
        }
        assert_eq!(page, timeline);
    }

    #[test]
    fn an_oversized_item_is_included_at_the_end_of_each_page() {
        let item = |id: &str, text: String| TimelineItem {
            turn: "turn".into(),
            id: id.into(),
            role: "assistant".into(),
            text,
            revision: 1,
            detail: Value::Null,
        };
        let context = item("prompt", "The question before the long reply".into());
        let long = || "x".repeat(OLDER_PAGE_BYTES + 1);
        let timeline = Timeline {
            items: vec![item("old", long()), context, item("new", long())],
            ..Default::default()
        };
        let recent = tail(&timeline);
        assert_eq!(recent.items.as_slice(), &timeline.items[1..]);
        assert_eq!(recent.hidden, 1);
        let (older, hidden) = page_before(&timeline, "turn", "prompt").unwrap();
        assert_eq!(older.as_slice(), &timeline.items[..1]);
        assert_eq!(hidden, 0);
    }
}
