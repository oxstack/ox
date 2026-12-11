//! The [`SLIM_ITEMS_VERSION`] form of timeline items: each item's content is sent once.
//!
//! The full form repeats a tool's content: `text` is the command and its output (or
//! the tool's label), which `detail.item` holds again, and a command's
//! `detail.output` is usually its `aggregated_output` once more. User and thinking
//! items repeat their `detail` in `text`. Such an item is sent with `text` empty and, when it equals the
//! aggregated output, without `detail.output`. [`TimelineItem::restore`] rebuilds both.
//! Replies, plans and every other `text` are sent as they are.
//!
//! A whole timeline goes out as its last [`TAIL_ITEMS`] items; `Timeline::hidden`
//! says how many the host holds before them.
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

/// The slim form of the last [`TAIL_ITEMS`] items of `timeline`, with `hidden`
/// counting the items before them.
pub fn tail(timeline: &Timeline) -> Timeline {
    let start = timeline.items.len().saturating_sub(TAIL_ITEMS);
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
    let start = end.saturating_sub(TAIL_ITEMS);
    Some((slim_items(&timeline.items[start..end]), start))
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
        Change::Transcript { timeline, .. } => *timeline = tail(timeline),
        Change::Items { items, .. }
        | Change::Revised { items, .. }
        | Change::Earlier { items, .. }
        | Change::Older { items, .. } => items.iter_mut().for_each(TimelineItem::slim),
        _ => (),
    }
}
