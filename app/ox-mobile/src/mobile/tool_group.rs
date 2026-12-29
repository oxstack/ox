//! Keep progress messages visible during long runs of consecutive tools.
use super::*;
use std::collections::VecDeque;

// Bound detail layout even when one turn contains thousands of tool calls.
const PAGE: usize = 8;

impl Mobile {
    pub(super) fn reveal_tool_match(&mut self, key: &ItemKey) {
        let page = self
            .owner()
            .and_then(|id| self.store()?.transcript(id))
            .and_then(|t| {
                matches!(t.row(t.row_index(key)?), Some(Row::Tools(keys)) if keys.len() > 1)
                    .then(|| key.clone())
            });
        self.set_tool_page(page);
    }

    fn set_tool_page(&mut self, next: Option<ItemKey>) {
        if self.tool_page == next {
            return;
        }
        if next.is_some() {
            self.hold_place();
        }
        if let Some(t) = self.owner().and_then(|id| self.store()?.transcript(id)) {
            for key in self.tool_page.iter().chain(next.iter()) {
                if let Some(i) = t.row_index(key) {
                    self.list.remeasure_items(i..i + 1);
                }
            }
        }
        self.tool_page = next;
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn tool_group(
        &self,
        index: usize,
        keys: &VecDeque<ItemKey>,
        transcript: &Transcript,
        entity: &Entity<Self>,
        layout: MarkdownLayout,
        window: &Window,
        cx: &mut App,
    ) -> AnyElement {
        let palette = Palette::get(cx);
        let start = self
            .tool_page
            .as_ref()
            .filter(|key| transcript.row_index(key) == Some(index))
            .and_then(|key| keys.iter().position(|k| k == key));
        let next = start.is_none().then(|| keys[0].clone());
        let mut failed = 0;
        let mut running = 0;
        for entry in keys.iter().filter_map(|k| transcript.entry(k)) {
            let (status, exit_code) = match &entry.item {
                Item::CommandExecution {
                    status, exit_code, ..
                } => (status, *exit_code),
                Item::FileChange { status, .. }
                | Item::AgentOperation { status, .. }
                | Item::McpToolCall { status, .. }
                | Item::ToolCall { status, .. }
                | Item::Unknown { status, .. } => (status, None),
                _ => continue,
            };
            match conversation_view::activity_status(status, exit_code).1 {
                Tone::Error | Tone::Warning => failed += 1,
                Tone::Accent => running += 1,
                _ => {}
            }
        }
        let calls = format!("{} tool calls", keys.len());
        let failures = (failed > 0).then(|| format!(" · {failed} failed"));
        let active = (running > 0).then(|| format!(" · {running} running"));
        let spoken = [Some(&calls), failures.as_ref(), active.as_ref()]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect::<String>();
        let action = if start.is_some() {
            "Collapse"
        } else {
            "Expand"
        };
        let mut group = column().gap_0().child(
            Button::new(("tool-group", index))
                .h(px(arcade::TOUCH_TARGET))
                .min_h(px(arcade::TOUCH_TARGET))
                .flex_shrink_0()
                .ghost()
                .justify_start()
                .w_full()
                // Only the failure is red, so a mostly green group stays calm.
                .child(
                    div()
                        .flex()
                        .items_center()
                        .min_w_0()
                        .text_color(rgb(palette.muted))
                        .child(
                            div()
                                .mr(px(8.))
                                .child(arcade::disclosure(palette.muted, start.is_some())),
                        )
                        .child(calls)
                        .children(
                            failures.map(|text| div().text_color(rgb(palette.error)).child(text)),
                        )
                        .children(active),
                )
                .accessibility_label(format!("{action} {spoken}"))
                .on_click(window.listener_for(entity, move |app, _, _, cx| {
                    app.set_tool_page(next.clone());
                    cx.notify();
                })),
        );
        if let Some(start) = start {
            let end = (start + PAGE).min(keys.len());
            group = group.children(keys.range(start..end).map(|key| {
                self.transcript_item(index, key, transcript, entity, layout, window, cx)
            }));
            if start > 0 || end < keys.len() {
                let mut pager = div().flex().flex_wrap().items_center().gap_2();
                for (id, title, offset) in [
                    (
                        "tools-before",
                        "Previous",
                        (start > 0).then_some(start.saturating_sub(PAGE)),
                    ),
                    ("tools-after", "Next", (end < keys.len()).then_some(end)),
                ] {
                    if let Some(offset) = offset {
                        let key = keys[offset].clone();
                        pager = pager.child(button((id, index), title).ghost().on_click(
                            window.listener_for(entity, move |app, _, _, cx| {
                                app.set_tool_page(Some(key.clone()));
                                app.list.scroll_to(gpui::ListOffset {
                                    item_ix: index,
                                    offset_in_item: px(0.),
                                });
                                cx.notify();
                            }),
                        ));
                    }
                }
                group = group.child(
                    pager.child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(format!("{}–{} of {}", start + 1, end, keys.len())),
                    ),
                );
            }
        }
        group.into_any_element()
    }
}
