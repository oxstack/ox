//! Decisions behind the conversation rows, kept apart from GPUI so they are
//! tested on the host.

use crate::arcade::Tone;
use ox_desk_core::transcript::item::{Content, Item};
use std::borrow::Cow;

/// Bytes of command output one "Show earlier output" step reveals.
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) const OUTPUT_STEP: usize = 4_000;

/// The end of a command's output, where results and errors are.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct OutputTail<'a> {
    pub(crate) text: &'a str,
    /// Lines before `text` that are not shown, a cut line included.
    pub(crate) hidden_lines: usize,
}

/// The last `limit` bytes of `output`, starting at a line when one begins early
/// in that range. Inside a longer line it starts at a character instead, so a
/// larger `limit` always shows more.
pub(crate) fn output_tail(output: &str, limit: usize) -> OutputTail<'_> {
    let output = output.trim_end();
    let Some(cut) = output.len().checked_sub(limit).filter(|cut| *cut > 0) else {
        return OutputTail {
            text: output,
            hidden_lines: 0,
        };
    };
    let cut = output.ceil_char_boundary(cut);
    let start = if output[..cut].ends_with('\n') {
        cut
    } else {
        output[cut..]
            .find('\n')
            .filter(|end| *end < limit / 2)
            .map_or(cut, |end| cut + end + 1)
    };
    let hidden = &output[..start];
    let breaks = hidden.bytes().filter(|byte| *byte == b'\n').count();
    OutputTail {
        text: &output[start..],
        hidden_lines: breaks + usize::from(!hidden.ends_with('\n')),
    }
}

/// How a tool, command or file edit ended, in words and the matching colour.
/// An empty status has no label.
pub(crate) fn activity_status(status: &str, exit_code: Option<i32>) -> (String, Tone) {
    if let Some(code) = exit_code.filter(|code| *code != 0) {
        return (format!("EXIT {code}"), Tone::Error);
    }
    match status.trim() {
        "inProgress" | "in_progress" | "running" | "pending" | "started" => {
            ("RUNNING".into(), Tone::Accent)
        }
        "completed" | "complete" | "success" | "succeeded" => ("DONE".into(), Tone::Success),
        "failed" | "error" => ("FAILED".into(), Tone::Error),
        "declined" | "denied" => ("DECLINED".into(), Tone::Warning),
        "background" => ("IN BACKGROUND".into(), Tone::Muted),
        other => (other.to_uppercase(), Tone::Muted),
    }
}

/// What a person sent, as they typed it. Attachments keep their path or a
/// plain note.
pub(crate) fn prompt_text(content: &[Content]) -> String {
    content
        .iter()
        .map(|part| {
            part.text
                .as_deref()
                .or(part.path.as_deref())
                .unwrap_or("Attached image")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The part of a transcript row that a Copy button puts on the clipboard.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CopyPart {
    /// The whole message or plan, as its source.
    Message,
    /// Everything a command printed.
    Output,
}

impl CopyPart {
    /// Keeps each button's feedback apart from other copies of the same row.
    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Message => "part:message",
            Self::Output => "part:output",
        }
    }
}

/// The exact text to copy, read when the person taps. `live` is output still
/// arriving outside the item, which replaces the recorded copy.
pub(crate) fn copy_source<'a>(
    item: &'a Item,
    live: &'a str,
    part: CopyPart,
) -> Option<Cow<'a, str>> {
    let text = match (part, item) {
        (CopyPart::Message, Item::UserMessage { content, source }) => {
            let text = prompt_text(content);
            Cow::Owned(
                ox_desk_core::session_message::relay(*source, &text)
                    .map_or(text, |message| message.excerpt()),
            )
        }
        (CopyPart::Message, Item::AgentMessage { text, .. } | Item::Plan { text }) => {
            Cow::Borrowed(text.as_str())
        }
        (
            CopyPart::Output,
            Item::CommandExecution {
                aggregated_output, ..
            },
        ) => Cow::Borrowed(command_output(aggregated_output.as_deref(), live)),
        _ => return None,
    };
    (!text.trim().is_empty()).then_some(text)
}

/// A running command's output arrives beside the item; the item holds it once
/// the command ends.
pub(crate) fn command_output<'a>(recorded: Option<&'a str>, live: &'a str) -> &'a str {
    if live.is_empty() {
        recorded.unwrap_or_default()
    } else {
        live
    }
}

/// The last `limit` bytes of `text` at a character boundary, and whether that
/// left anything out. A phone clipboard can refuse a larger copy.
pub(crate) fn clipboard_tail(text: &str, limit: Option<usize>) -> (&str, bool) {
    match limit.and_then(|limit| text.len().checked_sub(limit)) {
        Some(cut) if cut > 0 => (&text[text.ceil_char_boundary(cut)..], true),
        _ => (text, false),
    }
}

/// What an approval shows beyond its own detail. A blank preview, or one that
/// repeats the command already on screen, adds nothing.
pub(crate) fn approval_preview(preview: Option<String>, command: Option<&str>) -> Option<String> {
    preview.filter(|text| {
        !text.trim().is_empty() && command.is_none_or(|command| command.trim() != text.trim())
    })
}

/// What stands in for a conversation without rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EmptyStage {
    /// A new chat, or a saved one that has no messages.
    Ready,
    Loading,
    /// The history is not here and nothing is fetching it.
    Unavailable,
}

pub(crate) struct History {
    pub(crate) ready: bool,
    pub(crate) failed: bool,
}

/// `history` is the open thread's transcript, once the phone has one.
/// `connected` includes a link that is just being opened or reopened.
pub(crate) fn empty_stage(saved: bool, connected: bool, history: Option<History>) -> EmptyStage {
    match history {
        _ if !saved => EmptyStage::Ready,
        Some(history) if history.ready => EmptyStage::Ready,
        Some(history) if history.failed => EmptyStage::Unavailable,
        _ if connected => EmptyStage::Loading,
        _ => EmptyStage::Unavailable,
    }
}

/// The jump control's label, with a count of rows that arrived below.
pub(crate) fn jump_label(unseen: usize) -> String {
    match unseen {
        0 => "Latest".into(),
        count => format!("{count} new"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_shows_its_end_from_a_line_start_and_counts_what_is_hidden() {
        let output = "one\ntwo\nthree\nerror: failed\n";
        assert_eq!(
            output_tail(output, 1_000),
            OutputTail {
                text: "one\ntwo\nthree\nerror: failed",
                hidden_lines: 0
            }
        );
        // The cut lands inside "three", which is then hidden as a whole.
        assert_eq!(
            output_tail(output, 16),
            OutputTail {
                text: "error: failed",
                hidden_lines: 3
            }
        );
        // The cut lands exactly on a line start and keeps that line.
        assert_eq!(output_tail(output, 13).text, "error: failed");
        assert_eq!(output_tail(output, 19).text, "three\nerror: failed");
        assert_eq!(output_tail(output, 19).hidden_lines, 2);
    }

    #[test]
    fn one_very_long_line_is_cut_at_a_character() {
        let output = "é".repeat(100);
        let tail = output_tail(&output, 51);
        assert_eq!(tail.text, "é".repeat(25));
        assert_eq!(tail.hidden_lines, 1);
        assert_eq!(output_tail("", 10).text, "");
    }

    #[test]
    fn every_step_into_a_long_line_shows_more() {
        let output = format!("start\n{}\ndone", "x".repeat(20 * OUTPUT_STEP));
        let mut shown = 0;
        for step in 1..=20 {
            let tail = output_tail(&output, step * OUTPUT_STEP);
            assert!(tail.text.len() > shown, "step {step} shows nothing new");
            assert!(tail.text.ends_with("x\ndone"));
            shown = tail.text.len();
        }
        assert_eq!(output_tail(&output, 21 * OUTPUT_STEP).hidden_lines, 0);
    }

    #[test]
    fn only_a_finished_edit_is_green() {
        assert_eq!(
            activity_status("completed", None),
            ("DONE".into(), Tone::Success)
        );
        for status in ["failed", "error"] {
            assert_eq!(
                activity_status(status, None),
                ("FAILED".into(), Tone::Error)
            );
        }
        for status in ["declined", "denied"] {
            assert_eq!(
                activity_status(status, None),
                ("DECLINED".into(), Tone::Warning)
            );
        }
        assert_eq!(
            activity_status("inProgress", None),
            ("RUNNING".into(), Tone::Accent)
        );
        assert_eq!(
            activity_status("completed", Some(101)),
            ("EXIT 101".into(), Tone::Error)
        );
        assert_eq!(activity_status("completed", Some(0)).1, Tone::Success);
        assert_eq!(activity_status("", None), (String::new(), Tone::Muted));
        assert_eq!(activity_status("cancelled", None).1, Tone::Muted);
        assert_eq!(
            activity_status("background", None),
            ("IN BACKGROUND".into(), Tone::Muted)
        );
    }

    fn part(text: Option<&str>, path: Option<&str>) -> Content {
        Content {
            text: text.map(str::to_owned),
            path: path.map(str::to_owned),
        }
    }

    #[test]
    fn copying_a_message_keeps_its_source() {
        let prompt = Item::UserMessage {
            source: None,
            content: vec![
                part(Some("# not a heading *here*"), None),
                part(None, Some("/tmp/a.png")),
                part(None, None),
            ],
        };
        assert_eq!(
            copy_source(&prompt, "", CopyPart::Message).as_deref(),
            Some("# not a heading *here*\n/tmp/a.png\nAttached image")
        );
        let reply = Item::AgentMessage {
            text: "See [the PR](https://example.com/1)".into(),
            is_update: false,
        };
        assert_eq!(
            copy_source(&reply, "", CopyPart::Message).as_deref(),
            Some("See [the PR](https://example.com/1)")
        );
        assert_eq!(copy_source(&reply, "", CopyPart::Output), None);
        assert_eq!(
            copy_source(&Item::Plan { text: " \n".into() }, "", CopyPart::Message),
            None
        );
    }

    #[test]
    fn output_still_arriving_replaces_the_recorded_copy() {
        assert_eq!(command_output(Some("old"), ""), "old");
        assert_eq!(command_output(Some("old"), "live"), "live");
        assert_eq!(command_output(None, ""), "");
    }

    #[test]
    fn a_large_copy_keeps_the_end_and_says_so() {
        assert_eq!(clipboard_tail("abc", None), ("abc", false));
        assert_eq!(clipboard_tail("abc", Some(3)), ("abc", false));
        assert_eq!(clipboard_tail("aébc", Some(3)), ("bc", true));
    }

    #[test]
    fn an_approval_preview_is_shown_once() {
        assert_eq!(approval_preview(None, None), None);
        assert_eq!(approval_preview(Some(" \n".into()), None), None);
        assert_eq!(approval_preview(Some("ls\n".into()), Some("ls")), None);
        assert_eq!(
            approval_preview(Some("a.rs\n+x".into()), Some("ls")).as_deref(),
            Some("a.rs\n+x")
        );
    }

    #[test]
    fn an_opening_thread_never_looks_like_a_new_chat() {
        let history = |ready, failed| Some(History { ready, failed });
        assert_eq!(empty_stage(false, true, None), EmptyStage::Ready);
        assert_eq!(empty_stage(true, true, None), EmptyStage::Loading);
        assert_eq!(
            empty_stage(true, true, history(false, false)),
            EmptyStage::Loading
        );
        assert_eq!(
            empty_stage(true, true, history(true, false)),
            EmptyStage::Ready
        );
        // Nothing is loading while offline or after an error.
        assert_eq!(empty_stage(true, false, None), EmptyStage::Unavailable);
        assert_eq!(
            empty_stage(true, true, history(false, true)),
            EmptyStage::Unavailable
        );
    }

    #[test]
    fn the_jump_control_counts_new_rows() {
        assert_eq!(jump_label(0), "Latest");
        assert_eq!(jump_label(3), "3 new");
    }
}
