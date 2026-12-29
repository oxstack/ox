//! Presentation of stock transcript items. Collapsed rows and expanded previews do bounded work.
use super::super::workbench::Workbench;
use super::tools::{OutputScroll, find_mark, occurrences};
use crate::appearance::{Palette, Step, mix};
use crate::kit::selectable::{self, Surface};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{
    ActiveTheme, Icon, IconName, Sizable as _,
    button::{Button, ButtonCustomVariant, ButtonVariants},
    text::{TextView, TextViewStyle},
};
use ox_desk_core::transcript::{Entry, item::Item};
use std::{
    cell::RefCell,
    collections::VecDeque,
    fmt::{self, Write},
    ops::Range,
    path::PathBuf,
    sync::Arc,
};

#[derive(Clone)]
pub(super) struct LinkContext {
    pub(super) workbench: WeakEntity<Workbench>,
    pub(super) cwd: PathBuf,
}

pub(super) const PAGE: usize = 12;
const PREVIEW_BYTES: usize = 6 * 1024;
const PREVIEW_HEAD: usize = 20;
const PREVIEW_TAIL: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CodeActionStyle {
    bg: u32,
    border: u32,
    fg: u32,
    hover_bg: u32,
    hover_border: u32,
    hover_fg: u32,
    active_bg: u32,
}

fn code_action_style(p: Palette, copied: bool) -> CodeActionStyle {
    if copied {
        let bg = mix(p.panel, p.success, 10);
        let hover_bg = mix(p.panel, p.success, 12);
        CodeActionStyle {
            bg,
            border: p.success,
            fg: p.success,
            hover_bg,
            hover_border: p.success,
            hover_fg: p.success,
            active_bg: hover_bg,
        }
    } else {
        CodeActionStyle {
            bg: mix(p.panel, p.bg, 45),
            border: p.line,
            fg: p.muted,
            hover_bg: p.raised,
            hover_border: p.line_strong,
            hover_fg: p.fg,
            active_bg: mix(p.panel, p.accent, 18),
        }
    }
}

fn code_block_metrics(text_base: u32) -> (f32, f32, f32) {
    let scale = text_base as f32 / 16.;
    let pill_h = (26. * scale).round().max(crate::kit::CHIP_HEIGHT);
    let icon_px = (12. * scale).round().max(12.);
    // `code_block_actions` sits 8 px from the top; keep an 8 px breathing gap above line 1.
    let top_pad = pill_h + 16.;
    (pill_h, icon_px, top_pad)
}

fn code_copy_key(scope: &str, span: Option<(usize, usize)>, code: &str) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut feed = |bytes: &[u8]| {
        for &byte in bytes {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    feed(&(scope.len() as u64).to_le_bytes());
    feed(scope.as_bytes());
    match span {
        Some((start, end)) => {
            feed(&[1]);
            feed(&(start as u64).to_le_bytes());
            feed(&(end as u64).to_le_bytes());
        }
        None => feed(&[0]),
    }
    feed(&(code.len() as u64).to_le_bytes());
    feed(code.as_bytes());
    format!("copy-code:{hash:016x}")
}

#[allow(clippy::too_many_arguments)]
fn code_action_button(
    id: &'static str,
    p: Palette,
    style: CodeActionStyle,
    pill_h: f32,
    icon_px: f32,
    icon: IconName,
    label: &'static str,
    accessibility_label: &'static str,
    tooltip: &'static str,
    cx: &App,
) -> Button {
    Button::new(id)
        .custom(
            ButtonCustomVariant::new(cx)
                .foreground(rgb(style.fg).into())
                .hover(rgb(style.hover_bg).into())
                .active(rgb(style.active_bg).into()),
        )
        .small()
        .compact()
        .h(px(pill_h))
        .px(px(crate::kit::SPACE_S))
        .rounded(px(crate::kit::CONTROL_RADIUS))
        .bg(rgb(style.bg))
        .border_1()
        .border_color(rgb(style.border))
        .text_size(p.text(Step::Meta))
        .text_color(rgb(style.fg))
        .icon(Icon::new(icon).size(px(icon_px)))
        .label(label)
        .accessibility_label(accessibility_label)
        .tooltip(tooltip)
}

pub(super) fn markdown(
    view: TextView,
    scope: SharedString,
    links: LinkContext,
    p: Palette,
) -> TextView {
    let (_, _, top_pad) = code_block_metrics(p.text_base);
    let mut card = StyleRefinement::default()
        .pt(px(top_pad))
        .pb(px(14.))
        .px_4()
        .rounded_lg()
        .min_w_0()
        .max_h(px(360.));
    card.overflow.y = Some(Overflow::Scroll);
    card.overflow.x = Some(Overflow::Scroll);
    let link_workbench = links.workbench.clone();
    let link_cwd = links.cwd.clone();
    let click_workbench = links.workbench;
    let click_cwd = links.cwd;
    // Columns are measured with 12 px of padding on each side unless a cell says otherwise, but
    // the padding a cell gets by default grows with the text size, and then its text wraps.
    let cell = StyleRefinement::default().px(px(12. * p.text_base as f32 / 16.));
    view.style(TextViewStyle::default().code_block(card).table_cell(cell))
        .on_link_click(move |url, event, window, cx| {
            let (activate, preview_local) = match event {
                ClickEvent::Mouse(click) => match click.up.button {
                    MouseButton::Left => (true, click.up.modifiers.alt),
                    MouseButton::Middle => (true, true),
                    _ => (false, false),
                },
                ClickEvent::Keyboard(_) => (true, false),
                ClickEvent::Touch(click) => (!click.long_press, false),
            };
            if !activate {
                return;
            }
            let _ = click_workbench.update(cx, |workbench, cx| {
                workbench.activate_markdown_link(
                    url.as_ref(),
                    &click_cwd,
                    preview_local,
                    window,
                    cx,
                );
            });
        })
        .code_block_actions(move |block, _, cx| {
            let code = block.code();
            let has_code = !code.is_empty();
            let lang = block.lang().filter(|lang| !lang.trim().is_empty());
            let shell = has_code
                && matches!(
                    lang.as_deref().map(str::trim),
                    Some("sh" | "shell" | "bash" | "zsh" | "fish")
                );
            let script = code.clone();
            let span = block.span.map(|span| (span.start, span.end));
            let key = code_copy_key(&scope, span, &code);
            let copied = has_code && crate::kit::copied_recently(&key);
            let p = Palette::get(cx);
            let (pill_h, icon_px, _) = code_block_metrics(p.text_base);
            let mono = cx.theme().mono_font_family.clone();
            let idle_style = code_action_style(p, false);
            let copy_style = code_action_style(p, copied);
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .when_some(lang, |bar, lang| {
                    bar.child(
                        div()
                            .font_family(mono.clone())
                            .text_size(p.text(Step::Meta))
                            .text_color(rgb(p.muted))
                            .px(px(crate::kit::SPACE_XS))
                            .child(lang),
                    )
                })
                .when(shell, |bar| {
                    let workbench = link_workbench.clone();
                    let directory = link_cwd.clone();
                    // The wrapper carries the window probe's mark: a button
                    // with its own hover style cannot take the mark as a child.
                    bar.child(
                        crate::platform::layout_probe::mark_element(
                            div().relative(),
                            &"open-shell-block".into(),
                            &"Open in terminal".into(),
                            true,
                        )
                        .child(
                            code_action_button(
                                "open-shell-block",
                                p,
                                idle_style,
                                pill_h,
                                icon_px,
                                IconName::SquareTerminal,
                                "Open in terminal",
                                "Open command in the conversation terminal",
                                "Put this command at the prompt of a terminal in this conversation",
                                cx,
                            )
                            .on_click(move |_, window, cx| {
                                let _ = workbench.update(cx, |workbench, cx| {
                                    workbench.open_shell_terminal(
                                        directory.clone(),
                                        Some(script.to_string()),
                                        window,
                                        cx,
                                    );
                                });
                            }),
                        ),
                    )
                })
                .when(has_code, |bar| {
                    bar.child(
                        code_action_button(
                            "copy-code",
                            p,
                            copy_style,
                            pill_h,
                            icon_px,
                            if copied {
                                IconName::Check
                            } else {
                                IconName::Copy
                            },
                            if copied { "Copied" } else { "Copy" },
                            if copied {
                                "Copied code block"
                            } else {
                                "Copy code block"
                            },
                            "Copy code block",
                            cx,
                        )
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(code.to_string()));
                            crate::kit::mark_copied(key.clone(), cx);
                        }),
                    )
                })
        })
}

fn kind(item: &Item) -> &'static str {
    match item {
        Item::CommandExecution { .. } => "Terminal",
        Item::FileChange { .. } => "Files",
        Item::AgentOperation { .. } => "Agent",
        Item::McpToolCall { .. } => "MCP",
        Item::WebSearch { .. } => "Search",
        _ => "Tool",
    }
}

fn status(item: &Item) -> &str {
    let status = match item {
        Item::CommandExecution { status, .. }
        | Item::FileChange { status, .. }
        | Item::AgentOperation { status, .. }
        | Item::McpToolCall { status, .. }
        | Item::ToolCall { status, .. }
        | Item::Unknown { status, .. } => status.as_str(),
        _ => "",
    };
    match status {
        "inProgress" | "running" => "Running",
        "completed" | "success" => "Done",
        "failed" | "error" => "Failed",
        "cancelled" | "canceled" => "Cancelled",
        "declined" => "Declined",
        "background" => "In background",
        other => other,
    }
}

fn compact(value: &str) -> String {
    // A trailing newline is not a cut: "git status\n" must not read "git status…".
    let value = value.trim_end();
    let mut result: String = value
        .chars()
        .take(96)
        .take_while(|c| !matches!(c, '\r' | '\n'))
        .collect();
    if result.len() < value.len() {
        result.push('…');
    }
    result
}

fn shell_summary(mut command: &str) -> String {
    // Stock Codex records the invocation and often wraps its script in a login shell.
    // Limit this shortcut to recognizable shells; details always keep the original.
    if let Some(split) = command[..command.floor_char_boundary(128.min(command.len()))].find(' ')
        && let (shell, args) = (&command[..split], &command[split + 1..])
        && matches!(
            shell.rsplit('/').next(),
            Some("sh" | "bash" | "zsh" | "fish")
        )
        && let Some(script) = args
            .strip_prefix("-lc ")
            .or_else(|| args.strip_prefix("-c "))
    {
        command = script
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| script.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(script);
    }
    compact(command)
}

/// Added and removed line counts over every change's diff.
#[cfg(test)]
pub(in crate::views) fn diff_stats<'a>(diffs: impl IntoIterator<Item = &'a str>) -> (usize, usize) {
    diffs.into_iter().fold((0, 0), |(added, removed), diff| {
        let (a, r) = ox_desk_core::transcript::item::diff_line_counts(diff);
        (added + a, removed + r)
    })
}

fn stats_label(changes: &[ox_desk_core::transcript::item::FileChange]) -> String {
    match ox_desk_core::transcript::item::changes_diff_stats(changes) {
        (0, 0) => String::new(),
        (added, removed) => format!(" · +{added} −{removed}"),
    }
}

pub(in crate::views) fn summary(item: &Item) -> String {
    match item {
        Item::CommandExecution { command, .. } => shell_summary(command),
        Item::FileChange { changes, .. } => match changes.as_slice() {
            [one] => format!("{}{}", compact(&one.path), stats_label(changes)),
            multiple => format!("{} changed files{}", multiple.len(), stats_label(changes)),
        },
        Item::AgentOperation { tool, .. } | Item::ToolCall { tool, .. } => compact(tool),
        Item::McpToolCall { server, tool, .. } => {
            format!("{} / {}", compact(server), compact(tool))
        }
        Item::WebSearch { query } => compact(query),
        Item::Unknown { kind, .. } => compact(kind),
        _ => String::new(),
    }
}

/// Only inspect one page of calls on the collapsed path. Mixed and larger
/// groups retain the existing latest-tool summary.
pub(super) fn file_activity<'a>(
    count: usize,
    items: impl Iterator<Item = &'a Item>,
) -> Option<String> {
    if !(2..=PAGE).contains(&count) {
        return None;
    }
    let (mut edits, mut reads) = (0, 0);
    for item in items.take(count + 1) {
        match item {
            Item::FileChange { .. } => edits += 1,
            Item::ToolCall { tool, .. } if matches!(tool.as_str(), "Read" | "read_file") => {
                reads += 1;
            }
            _ => return None,
        }
    }
    if edits + reads != count {
        return None;
    }
    let edit_label = if edits == 1 { "edit" } else { "edits" };
    let read_label = if reads == 1 { "read" } else { "reads" };
    Some(match (edits, reads) {
        (0, _) => format!("{reads} {read_label}"),
        (_, 0) => format!("{edits} {edit_label}"),
        _ => format!("{edits} {edit_label}, {reads} {read_label}"),
    })
}

pub(super) fn header(
    index: usize,
    latest: &Entry,
    group_title: Option<String>,
    expanded: bool,
    p: Palette,
    mono: &SharedString,
    toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    let failed_exit = match latest.item {
        Item::CommandExecution {
            exit_code: Some(n), ..
        } if n != 0 => Some(n),
        _ => None,
    };
    let status = status(&latest.item);
    let status_label = failed_exit.map_or_else(|| compact(status), |n| format!("Exit {n}"));
    let (title, detail) = if let Some(title) = group_title {
        (
            title,
            format!(
                "Latest · {} · {}",
                kind(&latest.item),
                summary(&latest.item)
            ),
        )
    } else {
        (kind(&latest.item).to_owned(), summary(&latest.item))
    };
    let color = match status {
        _ if failed_exit.is_some() => p.error,
        "Failed" | "Declined" => p.error,
        "Running" => p.accent,
        _ => p.muted,
    };
    Button::new(("tool-group", index))
        .ghost()
        .compact()
        .w_full()
        .min_w_0()
        .h(px(31.))
        .px_2()
        .overflow_hidden()
        .accessibility_label(format!("{title} {detail} {status}"))
        .on_click(toggle)
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .w_full()
                .min_w_0()
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(rgb(p.muted))
                        .child(if expanded { "▾" } else { "▸" }),
                )
                .child(
                    div()
                        .text_size(p.text(Step::Ui))
                        .flex_shrink_0()
                        .child(title),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(mono.clone())
                        .text_size(p.text(Step::Meta))
                        .text_color(rgb(p.muted))
                        .child(detail),
                )
                .when(!status_label.is_empty(), |d| {
                    d.child(
                        div()
                            .flex_shrink_0()
                            .text_size(p.text(Step::Meta))
                            .text_color(rgb(color))
                            .child(status_label),
                    )
                }),
        )
}

fn write_detail(item: &Item, output: &str, to: &mut impl Write) -> fmt::Result {
    match item {
        Item::CommandExecution {
            command,
            aggregated_output,
            exit_code,
            ..
        } => {
            write!(to, "$ {command}")?;
            if let Some(text) = aggregated_output.as_deref().filter(|text| !text.is_empty()) {
                write!(to, "\n{text}")?;
            }
            if let Some(code) = exit_code {
                write!(to, "\nExit {code}")?;
            }
        }
        Item::FileChange { changes, .. } => {
            for (i, c) in changes.iter().enumerate() {
                if i > 0 {
                    to.write_char('\n')?;
                }
                write!(to, "{}\n{}", c.path, c.diff)?;
            }
        }
        Item::AgentOperation {
            tool,
            receiver_thread_ids,
            ..
        } => {
            to.write_str(tool)?;
            for id in receiver_thread_ids {
                write!(to, "\n{id}")?;
            }
        }
        Item::McpToolCall { server, tool, .. } => write!(to, "{server} / {tool}")?,
        Item::WebSearch { query } => to.write_str(query)?,
        Item::ToolCall { tool, .. } => to.write_str(tool)?,
        Item::Unknown { kind, status } => write!(to, "{kind} {status}")?,
        _ => (),
    }
    if !output.is_empty() {
        write!(to, "\n{output}")?;
    }
    Ok(())
}

pub(super) fn full_text(entry: &Entry) -> String {
    let mut result = String::new();
    write_detail(&entry.item, &entry.output, &mut result).expect("writing to a string");
    result
}

/// The command a tool ran and what it printed, for copying one without the other.
pub(super) fn command_and_output(entry: &Entry) -> (Option<String>, Option<String>) {
    let Item::CommandExecution {
        command,
        aggregated_output,
        ..
    } = &entry.item
    else {
        return (None, None);
    };
    let output = [aggregated_output.as_deref().unwrap_or(""), &entry.output]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    (
        Some(command.clone()),
        (!output.is_empty()).then_some(output),
    )
}

/// The line of a tool's details on which `query` first appears.
pub(super) fn matching_line(entry: &Entry, show_all: bool, query: &str) -> Option<usize> {
    let (text, _) = detail_text_parts(&entry.item, &entry.output, show_all);
    let found = occurrences(&text, query).into_iter().next()?;
    Some(text[..found.start].matches('\n').count())
}

pub(super) fn output_line_height(p: Palette) -> Pixels {
    (p.text(Step::Ui) * 1.45).round()
}

const PREVIEW_HALF: usize = PREVIEW_BYTES / 2;

/// Streaming collector that computes the collapsed preview directly from `write_detail`
/// without allocating the entire detail string when `show_all == false`.
struct PreviewCollector {
    total_bytes: usize,
    newlines: usize,
    last_was_newline: bool,
    short: Option<String>,
    head: String,
    head_done: bool,
    tail: String,
}

impl PreviewCollector {
    fn new() -> Self {
        Self {
            total_bytes: 0,
            newlines: 0,
            last_was_newline: false,
            short: Some(String::new()),
            head: String::new(),
            head_done: false,
            tail: String::new(),
        }
    }

    fn line_count(&self) -> usize {
        if self.total_bytes == 0 {
            0
        } else if self.last_was_newline {
            self.newlines
        } else {
            self.newlines + 1
        }
    }

    fn push_head(&mut self, s: &str) {
        if self.head_done {
            return;
        }
        let room = PREVIEW_HALF - self.head.len();
        if s.len() <= room {
            self.head.push_str(s);
            if self.head.len() == PREVIEW_HALF {
                self.head_done = true;
            }
        } else {
            let take = s.floor_char_boundary(room);
            self.head.push_str(&s[..take]);
            self.head_done = true;
        }
    }

    fn push_tail(&mut self, s: &str) {
        const KEEP: usize = PREVIEW_HALF + 1;
        if s.len() >= KEEP {
            let start = s.floor_char_boundary(s.len() - KEEP);
            self.tail.clear();
            self.tail.push_str(&s[start..]);
            return;
        }
        self.tail.push_str(s);
        if self.tail.len() > KEEP * 2 {
            let start = self.tail.floor_char_boundary(self.tail.len() - KEEP);
            self.tail.drain(..start);
        }
    }

    fn finish(self) -> (String, bool) {
        let lines = self.line_count();
        if lines <= PREVIEW_HEAD + PREVIEW_TAIL && self.total_bytes <= PREVIEW_BYTES {
            return (self.short.unwrap_or_default(), false);
        }
        let (head, tail, hidden) = if lines > PREVIEW_HEAD + PREVIEW_TAIL {
            let head_end = self
                .head
                .match_indices('\n')
                .nth(PREVIEW_HEAD - 1)
                .map_or(self.head.len(), |(i, _)| i);
            let tail_start = self
                .tail
                .rmatch_indices('\n')
                .nth(PREVIEW_TAIL - 1)
                .map_or(0, |(i, _)| i + 1);
            let head = &self.head[..head_end];
            let tail = &self.tail[tail_start..];
            let tail = &tail[tail.ceil_char_boundary(tail.len().saturating_sub(PREVIEW_HALF))..];
            (
                head,
                tail,
                format!("{} lines", lines - PREVIEW_HEAD - PREVIEW_TAIL),
            )
        } else {
            let head = self.head.as_str();
            let tail_cut = self.tail.len().saturating_sub(PREVIEW_HALF);
            let tail = &self.tail[self.tail.ceil_char_boundary(tail_cut)..];
            let hidden_bytes = self
                .total_bytes
                .saturating_sub(tail.len())
                .saturating_sub(head.len());
            (head, tail, format!("{hidden_bytes} bytes"))
        };
        (format!("{head}\n… {hidden} hidden …\n{tail}"), true)
    }
}

impl Write for PreviewCollector {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if s.is_empty() {
            return Ok(());
        }
        self.total_bytes += s.len();
        self.newlines += s.bytes().filter(|&b| b == b'\n').count();
        self.last_was_newline = s.ends_with('\n');
        self.push_head(s);
        self.push_tail(s);
        let lines = self.line_count();
        if let Some(short) = &mut self.short {
            if self.total_bytes <= PREVIEW_BYTES && lines <= PREVIEW_HEAD + PREVIEW_TAIL {
                short.push_str(s);
            } else {
                self.short = None;
            }
        }
        Ok(())
    }
}

fn is_truncated(full: &str) -> bool {
    full.len() > PREVIEW_BYTES || full.lines().nth(PREVIEW_HEAD + PREVIEW_TAIL).is_some()
}

fn detail_text_parts(item: &Item, output: &str, show_all: bool) -> (String, bool) {
    if show_all {
        let mut full = String::new();
        write_detail(item, output, &mut full).expect("writing to a string");
        let truncated = is_truncated(&full);
        (full, truncated)
    } else {
        let mut collector = PreviewCollector::new();
        write_detail(item, output, &mut collector).expect("collecting preview text");
        collector.finish()
    }
}

/// What the collapsed output shows: the whole text when short, otherwise its head and tail with
/// a marker for what is hidden, because errors and totals sit at the end. The count is lines
/// hidden, or bytes hidden when a few lines are very long. `None` means nothing is hidden.
#[cfg(test)]
fn preview_text(full: &str) -> Option<String> {
    let lines = full.lines().count();
    if lines <= PREVIEW_HEAD + PREVIEW_TAIL && full.len() <= PREVIEW_BYTES {
        return None;
    }
    let (head, tail, hidden) = if lines > PREVIEW_HEAD + PREVIEW_TAIL {
        let head_end = full
            .match_indices('\n')
            .nth(PREVIEW_HEAD - 1)
            .map_or(full.len(), |(i, _)| i);
        let tail_start = full
            .rmatch_indices('\n')
            .nth(PREVIEW_TAIL - 1)
            .map_or(0, |(i, _)| i + 1);
        (
            &full[..head_end],
            &full[tail_start..],
            format!("{} lines", lines - PREVIEW_HEAD - PREVIEW_TAIL),
        )
    } else {
        let half = PREVIEW_BYTES / 2;
        let head_end = full.floor_char_boundary(half);
        let tail_start = full.ceil_char_boundary(full.len() - half);
        (
            &full[..head_end],
            &full[tail_start..],
            format!("{} bytes", tail_start - head_end),
        )
    };
    // A head or tail made of very long lines is still clamped.
    let head = &head[..head.floor_char_boundary(PREVIEW_BYTES / 2)];
    let tail = &tail[tail.ceil_char_boundary(tail.len().saturating_sub(PREVIEW_BYTES / 2))..];
    Some(format!("{head}\n… {hidden} hidden …\n{tail}"))
}

/// One diff line's colour: additions and removals from the palette, hunk headers muted.
fn diff_color(line: &str, p: Palette) -> Option<u32> {
    if line.starts_with("+++") || line.starts_with("---") {
        None
    } else if line.starts_with('+') {
        Some(p.success)
    } else if line.starts_with('-') {
        Some(p.error)
    } else if line.starts_with("@@") {
        Some(p.muted)
    } else {
        None
    }
}

/// Lines past which a diff is drawn as one run of text, not a row for each line.
const LONG_DIFF: usize = 200;
const DETAIL_CACHE_LIMIT: usize = 16;

#[derive(Clone, PartialEq, Eq)]
struct DetailCacheKey {
    copy_key: SharedString,
    revision: u64,
    show_all: bool,
    is_diff: bool,
    output_len: usize,
    payload_len: usize,
}

#[derive(Clone)]
struct CachedDetail {
    text: Arc<str>,
    truncated: bool,
    line_ranges: Arc<Vec<Range<usize>>>,
}

thread_local! {
    static DETAIL_CACHE: RefCell<VecDeque<(DetailCacheKey, CachedDetail)>> =
        const { RefCell::new(VecDeque::new()) };
}

fn payload_len(item: &Item) -> usize {
    match item {
        Item::FileChange { changes, .. } => {
            changes.iter().map(|c| c.path.len() + c.diff.len()).sum()
        }
        Item::CommandExecution {
            command,
            aggregated_output,
            ..
        } => command.len() + aggregated_output.as_deref().map_or(0, str::len),
        _ => 0,
    }
}

fn line_ranges(text: &str) -> Vec<Range<usize>> {
    let base = text.as_ptr() as usize;
    text.lines()
        .map(|line| {
            let start = line.as_ptr() as usize - base;
            start..start + line.len()
        })
        .collect()
}

fn cached_detail(
    entry: &Entry,
    copy_key: &SharedString,
    show_all: bool,
    is_diff: bool,
) -> CachedDetail {
    cached_detail_parts(
        &entry.item,
        &entry.output,
        entry.revision,
        copy_key,
        show_all,
        is_diff,
    )
}

fn cached_detail_parts(
    item: &Item,
    output: &str,
    revision: u64,
    copy_key: &SharedString,
    show_all: bool,
    is_diff: bool,
) -> CachedDetail {
    let key = DetailCacheKey {
        copy_key: copy_key.clone(),
        revision,
        show_all,
        is_diff,
        output_len: output.len(),
        payload_len: payload_len(item),
    };
    DETAIL_CACHE.with_borrow_mut(|cache| {
        if let Some(pos) = cache.iter().position(|(k, _)| k == &key) {
            let (k, v) = cache.remove(pos).expect("index in bounds");
            let hit = v.clone();
            cache.push_back((k, v));
            return hit;
        }
        let (text, truncated) = detail_text_parts(item, output, show_all);
        let ranges = if is_diff {
            line_ranges(&text)
        } else {
            Vec::new()
        };
        let value = CachedDetail {
            text: Arc::from(text),
            truncated,
            line_ranges: Arc::new(ranges),
        };
        if cache.len() >= DETAIL_CACHE_LIMIT {
            cache.pop_front();
        }
        cache.push_back((key, value.clone()));
        value
    })
}

/// The subtle row tint behind one diff line, matching its ink.
fn diff_row_bg(line: &str, add_bg: u32, del_bg: u32) -> Option<u32> {
    if line.starts_with("+++") || line.starts_with("---") {
        None
    } else if line.starts_with('+') {
        Some(add_bg)
    } else if line.starts_with('-') {
        Some(del_bg)
    } else {
        None
    }
}

/// One diff line's row, tinted by what happened to it. `text` is the element that draws it.
fn diff_line_row(line: &str, text: impl IntoElement, p: Palette, add_bg: u32, del_bg: u32) -> Div {
    let mut row = div().w_full().px(px(4.)).child(text);
    if let Some(color) = diff_color(line, p) {
        row = row.text_color(rgb(color));
    }
    if let Some(background) = diff_row_bg(line, add_bg, del_bg) {
        row = row.bg(rgb(background));
    }
    row
}

/// The tints behind a long diff's lines, for the lines in view.
fn diff_tints(
    detail: &CachedDetail,
    line_height: Pixels,
    add_bg: u32,
    del_bg: u32,
) -> impl IntoElement {
    let (text, ranges) = (Arc::clone(&detail.text), Arc::clone(&detail.line_ranges));
    canvas(
        |_, _, _| {},
        move |area, _, window, _| {
            let view = window.content_mask().bounds;
            let above = ((view.top() - area.top()) / line_height).max(0.) as usize;
            let rows = (view.size.height / line_height) as usize + 2;
            for (place, range) in ranges.iter().enumerate().skip(above).take(rows) {
                if let Some(tint) = diff_row_bg(&text[range.clone()], add_bg, del_bg) {
                    let corner = point(area.left(), area.top() + line_height * place as f32);
                    let row = Bounds::new(corner, size(area.size.width, line_height));
                    window.paint_quad(fill(row, rgb(tint)));
                }
            }
        },
    )
    .absolute()
    .inset_0()
}

/// Holds text that does not wrap, in a flex row. It is as wide as the longest line, so the box
/// around it can scroll sideways; a plain block would end at the edge of that box.
fn unwrapped() -> Div {
    div().relative().flex_none().min_w_full()
}

/// How a tool's output takes part in the transcript around it.
pub(super) struct Output<'a> {
    /// Its row in the transcript and its place in the row, for copying in reading order.
    pub place: (usize, usize),
    /// What Find looks for, in lower case. Empty when Find is closed.
    pub query: &'a str,
    /// Set for the output Find stopped at.
    pub found: Option<&'a OutputScroll>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn detail(
    entry: &Entry,
    index: usize,
    copy_key: SharedString,
    grouped: bool,
    p: Palette,
    mono: &SharedString,
    show_all: bool,
    shown: Output<'_>,
    toggle_all: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    copy: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    report: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let is_diff = matches!(entry.item, Item::FileChange { .. });
    let detail = cached_detail(entry, &copy_key, show_all, is_diff);
    let truncated = detail.truncated;
    let copied = crate::kit::copied_recently(&copy_key);
    let add_bg = mix(p.nav, p.success, 12);
    let del_bg = mix(p.nav, p.error, 12);
    let long_diff = is_diff && detail.line_ranges.len() > LONG_DIFF;
    let line_height = output_line_height(p);
    let order = Surface::Transcript.order(shown.place.0, shown.place.1 << 12);
    let marks = {
        let (query, ink) = (shown.query.to_owned(), find_mark(p));
        move |text: &str| {
            occurrences(text, &query)
                .into_iter()
                .map(|range| (range, ink))
                .collect::<Vec<_>>()
        }
    };
    let output_box = div()
        .id(("tool-output", index))
        .w_full()
        .min_w_0()
        .max_h(px(190.))
        .overflow_scroll()
        .when_some(shown.found, |output, scroll| {
            output.track_scroll(&scroll.handle)
        })
        .bg(rgb(p.nav))
        .rounded_md()
        .p_2()
        .font_family(mono.clone())
        .text_size(p.text(Step::Ui))
        .line_height(line_height);
    // The first match is the one Find scrolled the box to.
    let reveal = |text: Option<TextLayout>, marks: &[(Range<usize>, HighlightStyle)]| {
        let (found, _) = marks.first()?;
        Some(shown.found?.reveal(text?, found.clone()))
    };
    let title = if grouped {
        format!(
            "{} · {} · {}",
            kind(&entry.item),
            summary(&entry.item),
            status(&entry.item)
        )
        .trim_end_matches(" · ")
        .to_owned()
    } else {
        "Details".to_owned()
    };
    div()
        .w_full()
        .min_w_0()
        .border_t_1()
        .border_color(rgb(p.line))
        .p_2()
        .child(
            div()
                .flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(p.text(Step::Meta))
                        .text_color(rgb(p.muted))
                        .child(title),
                )
                .when_some(
                    match entry.item {
                        Item::CommandExecution { exit_code, .. } => exit_code,
                        _ => None,
                    },
                    |d, code| {
                        d.child(
                            div()
                                .text_size(p.text(Step::Meta))
                                .flex_shrink_0()
                                .text_color(rgb(if code == 0 { p.muted } else { p.error }))
                                .child(format!("Exit {code}")),
                        )
                    },
                )
                .child(
                    Button::new(("copy-tool", index))
                        .ghost()
                        .compact()
                        .h(px(24.))
                        .label(if copied { "Copied ✓" } else { "Copy" })
                        .accessibility_label("Copy full tool details")
                        .tooltip("Copy full tool details")
                        .on_click(move |event, window, cx| {
                            copy(event, window, cx);
                            crate::kit::mark_copied(copy_key.clone(), cx);
                        }),
                )
                .when(
                    status(&entry.item) == "Failed"
                        || matches!(entry.item, Item::CommandExecution { exit_code: Some(code), .. } if code != 0),
                    |row| row.child(
                        crate::kit::send_to_agent(p, ("send-failed-tool", index), report)
                            .compact()
                            .h(px(24.)),
                    ),
                ),
        )
        .child(if long_diff {
            // One run of text however long the patch is, so a selection can leave the box
            // and copies every line, the blank ones included.
            let ink = detail.line_ranges.iter().filter_map(|range| {
                diff_color(&detail.text[range.clone()], p)
                    .map(|ink| (range.clone(), HighlightStyle::color(rgb(ink).into())))
            });
            let marks = marks(&detail.text);
            let highlights: Vec<_> = combine_highlights(ink, marks.clone()).collect();
            let text = selectable::text(
                ("tool-diff-text", index),
                SharedString::from(Arc::clone(&detail.text)),
                order,
                highlights,
            );
            let reveal = reveal(text.layout(), &marks);
            output_box
                .whitespace_nowrap()
                .flex()
                .items_start()
                .child(
                    unwrapped()
                        .px(px(4.))
                        .child(diff_tints(&detail, line_height, add_bg, del_bg))
                        .child(text)
                        .children(reveal),
                )
                .into_any_element()
        } else {
            output_box
                .when(!is_diff, |output| {
                    let marks = marks(&detail.text);
                    let text = selectable::text(
                        ("tool-output-text", index),
                        SharedString::from(Arc::clone(&detail.text)),
                        order,
                        marks.clone(),
                    );
                    let reveal = reveal(text.layout(), &marks);
                    output
                        .whitespace_nowrap()
                        .flex()
                        .items_start()
                        .child(unwrapped().child(text).children(reveal))
                })
                .when(is_diff, |output| {
                    let mut lines = selectable::Lines::new(("tool-diff-text", index), order);
                    let mut first = None;
                    let rows = detail.line_ranges.iter().map(|range| {
                        let line = &detail.text[range.clone()];
                        let marks = marks(line);
                        let text = lines.line(line.to_owned());
                        if first.is_none() {
                            first = reveal(Some(text.layout().clone()), &marks);
                        }
                        diff_line_row(line, text.with_highlights(marks), p, add_bg, del_bg)
                    });
                    let rows = div().flex().flex_col().children(rows).children(first);
                    output.child(lines.around(rows))
                })
                .into_any_element()
        })
        .when(truncated, |d| {
            d.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pt_1()
                    .child(
                        Button::new(("tool-show-all", index))
                            .ghost()
                            .compact()
                            .h(px(24.))
                            .label(if show_all { "Show less" } else { "Show all" })
                            .on_click(toggle_all),
                    )
                    .child(
                        div()
                            .text_size(p.text(Step::Meta))
                            .text_color(rgb(p.muted))
                            .child(if show_all {
                                "Showing the full output."
                            } else {
                                "Showing the start and end of a long output."
                            }),
                    ),
            )
        })
}
pub(super) fn more(
    remaining: usize,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    Button::new("more-tools")
        .ghost()
        .compact()
        .label(format!("Show {} more", remaining.min(PAGE)))
        .on_click(click)
}

#[cfg(test)]
mod tests {
    use super::{
        PAGE, PREVIEW_BYTES, compact, diff_stats, file_activity, preview_text, shell_summary,
        status, write_detail,
    };
    use ox_desk_core::transcript::item::Item;

    #[test]
    fn transcript_cards_summarize_stock_shells_without_changing_the_copy() {
        let command = "/usr/bin/bash -lc \"git status --short && echo '✓'\"";
        assert_eq!(shell_summary(command), "git status --short && echo '✓'");
        assert_eq!(
            shell_summary("python -c 'print(1)'"),
            "python -c 'print(1)'"
        );
        let item = Item::CommandExecution {
            cwd: None,
            command: command.into(),
            status: "completed".into(),
            aggregated_output: Some("answer".into()),
            exit_code: Some(0),
        };
        let mut copy = String::new();
        write_detail(&item, "", &mut copy).unwrap();
        assert_eq!(copy, format!("$ {command}\nanswer\nExit 0"));
        assert_eq!(status(&item), "Done");
        assert!(compact(&"界".repeat(130)).chars().count() <= 97);
        assert_eq!(compact("git status\n"), "git status");
        assert_eq!(compact("git status\n\n  "), "git status");
    }

    #[test]
    fn short_file_only_groups_summarize_reads_and_edits() {
        let edit = Item::FileChange {
            changes: Vec::new(),
            status: "completed".into(),
        };
        let read = Item::ToolCall {
            tool: "Read".into(),
            status: "completed".into(),
        };
        let search = Item::WebSearch {
            query: "fixture".into(),
        };
        assert_eq!(
            file_activity(3, [&edit, &read, &read].into_iter()).as_deref(),
            Some("1 edit, 2 reads")
        );
        assert_eq!(file_activity(2, [&edit, &search].into_iter()), None);
        assert_eq!(file_activity(2, [&edit].into_iter()), None);
        assert_eq!(file_activity(PAGE + 1, std::iter::repeat(&read)), None);
    }

    #[test]
    fn diff_stats_count_changed_lines_only() {
        let diff = "--- a\n+++ b\n@@ -1 +1 @@\n-old\n+new\n+more\n context";
        assert_eq!(diff_stats([diff]), (2, 1));
        assert_eq!(diff_stats(["", "+x"]), (1, 0));
    }

    #[test]
    fn transcript_cards_preview_keeps_head_and_tail() {
        let item = Item::ToolCall {
            tool: "fixture".into(),
            status: "failed".into(),
        };
        let output = format!("{}\nfull trailing line", "many lines\n".repeat(2000));
        let preview = preview_text(&full_text_of(&item, &output)).expect("long output is cut");
        assert!(preview.starts_with("fixture\nmany lines"));
        assert!(preview.ends_with("full trailing line"));
        assert!(preview.contains("lines hidden"));
        assert!(preview.lines().count() <= 42);
        let mut copy = String::new();
        write_detail(&item, &output, &mut copy).unwrap();
        assert_eq!(copy, format!("fixture\n{output}"));
        assert!(preview_text("short\noutput").is_none());
        let wide = "🦀".repeat(PREVIEW_BYTES);
        let cut = preview_text(&wide).unwrap();
        assert!(cut.len() <= PREVIEW_BYTES + 40);
        assert!(cut.contains("bytes hidden"));

        // Streaming collector matches preview_text byte-for-byte without allocating full_text.
        for (item_case, output_case) in [
            (
                Item::ToolCall {
                    tool: "short".into(),
                    status: "completed".into(),
                },
                "line 1\nline 2".to_owned(),
            ),
            (item.clone(), output.clone()),
            (
                Item::ToolCall {
                    tool: "wide".into(),
                    status: "completed".into(),
                },
                wide,
            ),
            (
                Item::CommandExecution {
                    cwd: None,
                    command: "big".into(),
                    status: "completed".into(),
                    aggregated_output: Some(format!(
                        "{}\n{}",
                        "a".repeat(PREVIEW_BYTES / 2 - 2),
                        "🦀".repeat(2000)
                    )),
                    exit_code: Some(0),
                },
                String::new(),
            ),
        ] {
            let full = full_text_of(&item_case, &output_case);
            let expected_preview = preview_text(&full);
            let (streamed, truncated) = super::detail_text_parts(&item_case, &output_case, false);
            assert_eq!(truncated, expected_preview.is_some());
            assert_eq!(streamed, expected_preview.unwrap_or_else(|| full.clone()));
            let (shown_all, truncated_all) =
                super::detail_text_parts(&item_case, &output_case, true);
            assert_eq!(shown_all, full);
            assert_eq!(truncated_all, truncated);
        }
    }

    fn full_text_of(item: &Item, output: &str) -> String {
        let mut text = String::new();
        write_detail(item, output, &mut text).unwrap();
        text
    }

    #[test]
    fn transcript_cards_have_registered_native_grammars() {
        use gpui_component::highlighter::LanguageRegistry;
        let registry = LanguageRegistry::singleton();
        for language in ["bash", "sh", "rust", "python", "json"] {
            assert!(registry.language(language).is_some(), "{language}");
        }
        assert!(registry.language("unknown-fixture").is_none());
    }

    #[test]
    fn code_copy_key_scopes_feedback_by_message_and_block_span() {
        let same = "cargo test --locked";
        let first = super::code_copy_key("thread-a/t1/i1", Some((0, 20)), same);
        let second_in_message = super::code_copy_key("thread-a/t1/i1", Some((40, 60)), same);
        let other_thread = super::code_copy_key("thread-b/t1/i1", Some((0, 20)), same);
        let repeat = super::code_copy_key("thread-a/t1/i1", Some((0, 20)), same);

        assert_eq!(first, repeat);
        assert_ne!(first, second_in_message);
        assert_ne!(first, other_thread);
    }

    #[test]
    fn code_action_pill_passes_wcag_aa_contrast_and_scales_clearance() {
        for light in [false, true] {
            let p = crate::appearance::Palette::house(light);
            for copied in [false, true] {
                let s = super::code_action_style(p, copied);
                assert!(
                    crate::appearance::contrast(s.fg, s.bg) >= 4.5,
                    "rest contrast failed (light={light}, copied={copied})"
                );
                assert!(
                    crate::appearance::contrast(s.hover_fg, s.hover_bg) >= 4.5,
                    "hover contrast failed (light={light}, copied={copied})"
                );
                assert!(
                    crate::appearance::contrast(s.fg, s.active_bg) >= 4.5,
                    "active contrast failed (light={light}, copied={copied})"
                );
            }
        }
        for base in [14, 16, 18, 20] {
            let (pill_h, icon_px, top_pad) = super::code_block_metrics(base);
            assert!(pill_h >= crate::kit::CHIP_HEIGHT);
            assert!(icon_px >= 12.0);
            assert!(top_pad >= pill_h + 16.0);
        }
    }

    #[test]
    fn line_ranges_matches_str_lines_exactly() {
        for sample in ["", "single", "a\nb\n", "a\r\nb\r\n\nc", "\n\n"] {
            let sliced: Vec<&str> = super::line_ranges(sample)
                .into_iter()
                .map(|r| &sample[r])
                .collect();
            let expected: Vec<&str> = sample.lines().collect();
            assert_eq!(sliced, expected, "sample={sample:?}");
        }
    }

    #[test]
    fn cached_detail_reuses_arc_and_invalidates_on_revision_or_toggle() {
        let diff: String = (0..250).map(|i| format!("+line {i}\n")).collect();
        let item = Item::FileChange {
            changes: vec![ox_desk_core::transcript::item::FileChange::new(
                "src/lib.rs",
                diff,
            )],
            status: "completed".into(),
        };
        let key: gpui::SharedString = "test-cache-key".into();
        let a = super::cached_detail_parts(&item, "", 1, &key, true, true);
        let b = super::cached_detail_parts(&item, "", 1, &key, true, true);
        assert!(std::sync::Arc::ptr_eq(&a.text, &b.text));
        assert!(std::sync::Arc::ptr_eq(&a.line_ranges, &b.line_ranges));
        assert!(a.line_ranges.len() > super::LONG_DIFF);

        let collapsed = super::cached_detail_parts(&item, "", 1, &key, false, true);
        assert!(!std::sync::Arc::ptr_eq(&a.text, &collapsed.text));

        let updated = super::cached_detail_parts(&item, "", 2, &key, true, true);
        assert!(!std::sync::Arc::ptr_eq(&a.text, &updated.text));
    }
}
