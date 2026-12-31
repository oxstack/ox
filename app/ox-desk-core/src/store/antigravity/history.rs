//! Read-only tail-first reader for Antigravity's local `transcript.jsonl` logs.
//!
//! Antigravity's ACP `session/load` replays an entire conversation from turn 1,
//! while `session/resume` attaches with zero replay. Reading the documented
//! `<appDataDir>/brain/<id>/.system_generated/logs/transcript.jsonl` from the
//! tail in bounded byte chunks lets OX open large sessions immediately and page
//! older history on demand via `LoadOlder`.
use super::wire;
use crate::{
    transcript::{
        ItemKey,
        item::{Content, FileChange, Item},
    },
    usage::{TokenCounts, TokenUsage},
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

/// Initial tail and older-page read window. Matches Claude's tail reader so large
/// conversations open in a few milliseconds without reading the full journal.
const TAIL_BYTES: u64 = 512 * 1024;
const SCAN_BUF: usize = 8 * 1024;
/// Upper bound when scanning backward to align a chunk to a `USER_INPUT` turn
/// boundary (guards against a single multi-megabyte turn forcing a full scan).
const MAX_TURN_BACKSCAN: u64 = 8 * 1024 * 1024;

#[derive(Debug)]
pub(super) struct Page {
    pub items: Vec<(ItemKey, Item, Option<String>)>,
    pub cursor: Option<String>,
    pub usage: Option<TokenUsage>,
}

pub(super) fn encode_cursor(source_id: &str, offset: u64) -> Option<String> {
    (offset > 0).then(|| format!("{source_id}:{offset}"))
}

pub(super) fn parse_cursor(cursor: &str) -> Option<(&str, u64)> {
    let (source, offset) = cursor.rsplit_once(':')?;
    if !valid_native_id(source) {
        return None;
    }
    let offset = offset.parse::<u64>().ok().filter(|offset| *offset > 0)?;
    Some((source, offset))
}

fn valid_native_id(native_id: &str) -> bool {
    !native_id.is_empty()
        && native_id != "."
        && native_id != ".."
        && !native_id.contains(['/', '\\', '\0'])
        && !native_id.chars().any(char::is_control)
}

fn app_data_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("ANTIGRAVITY_APP_DATA_DIR")
        && !dir.is_empty()
    {
        return Some(PathBuf::from(dir));
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|value| !value.is_empty())?;
    Some(PathBuf::from(home).join(".gemini").join("antigravity-cli"))
}

pub(super) fn transcript_path(native_id: &str) -> Option<PathBuf> {
    if !valid_native_id(native_id) {
        return None;
    }
    Some(
        app_data_dir()?
            .join("brain")
            .join(native_id)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl"),
    )
}

pub(super) fn has_transcript(native_id: &str) -> bool {
    transcript_path(native_id).is_some_and(|path| {
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
    })
}

/// Read the newest tail page of a saved Antigravity conversation from its local
/// `transcript.jsonl`. Returns `Ok(None)` when the local file is absent, empty,
/// or holds no renderable records yet (letting the caller fall back to ACP
/// `session/load`).
pub(super) fn read_tail(native_id: &str) -> io::Result<Option<Page>> {
    let Some(path) = transcript_path(native_id) else {
        return Ok(None);
    };
    read_tail_at(&path, native_id, TAIL_BYTES)
}

/// Read one older page strictly before `before` bytes from `native_id`'s local
/// `transcript.jsonl`.
pub(super) fn read_older(native_id: &str, before: u64) -> io::Result<Page> {
    let path = transcript_path(native_id).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid Antigravity session ID",
        )
    })?;
    read_older_at(&path, native_id, before, TAIL_BYTES)
}

fn read_tail_at(path: &Path, native_id: &str, window: u64) -> io::Result<Option<Page>> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() == 0 {
        return Ok(None);
    }
    let (start, steps) = read_backward_chunk(&mut file, meta.len(), window)?;
    let usage = extract_usage(&steps);
    let items = project_steps(&steps);
    if items.is_empty() && start == 0 {
        return Ok(None);
    }
    Ok(Some(Page {
        items,
        cursor: encode_cursor(native_id, start),
        usage,
    }))
}

fn read_older_at(path: &Path, native_id: &str, before: u64, window: u64) -> io::Result<Page> {
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other(
            "Antigravity transcript is not a regular file",
        ));
    }
    let end = before.min(meta.len());
    if end == 0 {
        return Ok(Page {
            items: Vec::new(),
            cursor: None,
            usage: None,
        });
    }
    let (start, steps) = read_backward_chunk(&mut file, end, window)?;
    let items = project_steps(&steps);
    Ok(Page {
        items,
        cursor: encode_cursor(native_id, start),
        usage: None,
    })
}

#[derive(Debug, Deserialize)]
struct RawStep {
    #[serde(default)]
    step_index: u64,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    error: Option<Value>,
    #[serde(default)]
    tool_calls: Vec<RawToolCall>,
    #[serde(default)]
    input_tokens: Option<i64>,
    #[serde(default)]
    cache_read_tokens: Option<i64>,
    #[serde(default)]
    output_tokens: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct RawToolCall {
    #[serde(default)]
    name: String,
    #[serde(default)]
    args: BTreeMap<String, Value>,
}

struct LocatedStep {
    offset: u64,
    step: RawStep,
}

/// Find a clean `\n` line boundary strictly before `end`, stepping back by at
/// least `window` bytes (doubling the span if a single line is wider than
/// `window`). Returns `0` when the beginning of the file is reached.
fn chunk_start(file: &mut File, end: u64, window: u64) -> io::Result<u64> {
    if end <= window {
        return Ok(0);
    }
    let mut span = window.max(1);
    let mut scanned_to = end;
    let mut buf = [0u8; SCAN_BUF];
    loop {
        let probe = end.saturating_sub(span);
        if probe == 0 {
            return Ok(0);
        }
        file.seek(SeekFrom::Start(probe))?;
        let mut pos = probe;
        let limit = scanned_to;
        while pos < limit {
            let want = ((limit - pos) as usize).min(buf.len());
            let read = file.read(&mut buf[..want])?;
            if read == 0 {
                break;
            }
            if let Some(nl) = buf[..read].iter().position(|byte| *byte == b'\n') {
                let candidate = pos + nl as u64 + 1;
                if candidate < end {
                    return Ok(candidate);
                }
            }
            pos += read as u64;
        }
        scanned_to = probe;
        span = span.saturating_mul(2);
    }
}

fn read_raw_range(file: &mut File, start: u64, end: u64) -> io::Result<Vec<LocatedStep>> {
    if start >= end {
        return Ok(Vec::new());
    }
    file.seek(SeekFrom::Start(start))?;
    let mut reader = BufReader::new(file.take(end - start));
    let mut steps = Vec::new();
    let mut offset = start;
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 {
            break;
        }
        let record_offset = offset;
        offset += read as u64;
        let trimmed = trim_ascii_bytes(&line);
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(step) = serde_json::from_slice::<RawStep>(trimmed) {
            steps.push(LocatedStep {
                offset: record_offset,
                step,
            });
        }
    }
    Ok(steps)
}

fn trim_ascii_bytes(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map_or(start, |idx| idx + 1);
    &bytes[start..end]
}

fn is_turn_start(step: &RawStep) -> bool {
    step.kind == "USER_INPUT"
}

/// Read backward from `end` in bounded windows until we have at least one
/// visible record aligned on a `USER_INPUT` turn boundary, or we reach byte 0,
/// or we hit `MAX_TURN_BACKSCAN` (in which case we align on the first
/// `PLANNER_RESPONSE` so no orphaned `GENERIC` tool outputs sit at the front).
fn read_backward_chunk(file: &mut File, end: u64, window: u64) -> io::Result<(u64, Vec<RawStep>)> {
    let mut cur_end = end;
    let mut batches: Vec<Vec<LocatedStep>> = Vec::new();
    let mut scanned = 0u64;
    let actual_start = loop {
        let raw_start = chunk_start(file, cur_end, window)?;
        let mut batch = read_raw_range(file, raw_start, cur_end)?;
        scanned = scanned.saturating_add(cur_end.saturating_sub(raw_start));
        if raw_start == 0 {
            batches.push(batch);
            break 0;
        }
        // Prefer starting on a clean USER_INPUT turn boundary. Earlier batches
        // had no USER_INPUT (otherwise the loop would already have exited), so
        // only the newly read batch needs scanning.
        if let Some(idx) = batch.iter().position(|entry| is_turn_start(&entry.step)) {
            let aligned = batch[idx].offset;
            batch.drain(..idx);
            batches.push(batch);
            break aligned;
        }
        batches.push(batch);
        if scanned >= MAX_TURN_BACKSCAN {
            // Single turn larger than MAX_TURN_BACKSCAN: snap forward to the first
            // PLANNER_RESPONSE so leading GENERIC outputs stay with their planner
            // record in the older page `[0..actual_start)`.
            let found = batches
                .iter()
                .enumerate()
                .rev()
                .find_map(|(batch_idx, entries)| {
                    entries
                        .iter()
                        .position(|entry| entry.step.kind == "PLANNER_RESPONSE")
                        .map(|step_idx| (batch_idx, step_idx, entries[step_idx].offset))
                });
            if let Some((batch_idx, step_idx, aligned)) = found {
                batches.truncate(batch_idx + 1);
                batches[batch_idx].drain(..step_idx);
                break aligned;
            }
        }
        cur_end = raw_start;
    };
    let total: usize = batches.iter().map(Vec::len).sum();
    let mut steps = Vec::with_capacity(total);
    for batch in batches.into_iter().rev() {
        steps.extend(batch.into_iter().map(|entry| entry.step));
    }
    Ok((actual_start, steps))
}

fn extract_usage(steps: &[RawStep]) -> Option<TokenUsage> {
    let step = steps.iter().rev().find(|step| {
        step.kind == "PLANNER_RESPONSE"
            && (step.input_tokens.unwrap_or(0) > 0
                || step.cache_read_tokens.unwrap_or(0) > 0
                || step.output_tokens.unwrap_or(0) > 0)
    })?;
    let input = step.input_tokens.unwrap_or(0).max(0);
    let cached = step.cache_read_tokens.unwrap_or(0).max(0);
    let output = step.output_tokens.unwrap_or(0).max(0);
    let total_tokens = input.saturating_add(cached).saturating_add(output);
    let counts = TokenCounts {
        total_tokens,
        input_tokens: input,
        output_tokens: output,
        cached_input_tokens: cached,
        reasoning_output_tokens: 0,
    };
    Some(TokenUsage {
        total: counts.clone(),
        last: counts,
        model_context_window: None,
    })
}

fn project_steps(steps: &[RawStep]) -> Vec<(ItemKey, Item, Option<String>)> {
    let mut out = Vec::new();
    let mut current_turn: Option<String> = None;
    let mut idx = 0;
    while idx < steps.len() {
        let step = &steps[idx];
        match step.kind.as_str() {
            "USER_INPUT" => {
                let turn = format!("step:{}", step.step_index);
                current_turn = Some(turn.clone());
                let raw = step.content.as_deref().unwrap_or_default();
                let (source, text) = clean_user_input(raw);
                if !text.is_empty() {
                    out.push((
                        ItemKey {
                            turn,
                            item: format!("user:{}", step.step_index),
                        },
                        Item::UserMessage {
                            source,
                            content: vec![Content {
                                text: Some(text),
                                path: None,
                            }],
                        },
                        None,
                    ));
                }
                idx += 1;
            }
            "PLANNER_RESPONSE" => {
                let turn = current_turn
                    .get_or_insert_with(|| format!("step:{}", step.step_index))
                    .clone();
                if let Some(thinking) = step
                    .thinking
                    .as_deref()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                {
                    out.push((
                        ItemKey {
                            turn: turn.clone(),
                            item: format!("thought:{}", step.step_index),
                        },
                        Item::Reasoning {
                            summary: vec![thinking.to_owned()],
                        },
                        None,
                    ));
                }
                if let Some(content) = step
                    .content
                    .as_deref()
                    .filter(|text| !text.trim().is_empty())
                {
                    out.push((
                        ItemKey {
                            turn: turn.clone(),
                            item: format!("agent:{}", step.step_index),
                        },
                        Item::AgentMessage {
                            text: content.to_owned(),
                            is_update: false,
                        },
                        None,
                    ));
                }
                // Collect matching GENERIC tool outputs immediately following this planner step.
                let mut results: Vec<&RawStep> = Vec::with_capacity(step.tool_calls.len());
                let mut scan = idx + 1;
                while results.len() < step.tool_calls.len() && scan < steps.len() {
                    match steps[scan].kind.as_str() {
                        "GENERIC" => {
                            results.push(&steps[scan]);
                            scan += 1;
                        }
                        "SYSTEM_MESSAGE" | "CHECKPOINT" => {
                            scan += 1;
                        }
                        _ => break,
                    }
                }
                for (tool_idx, call) in step.tool_calls.iter().enumerate() {
                    let result = results.get(tool_idx).copied();
                    let args = decode_tool_args(&call.args);
                    if call.name == "update_steps" {
                        if let Some(steps_val) = args.get("steps")
                            && let Some(plan) = wire::checklist(steps_val, "title")
                        {
                            out.push((
                                ItemKey {
                                    turn: turn.clone(),
                                    item: format!("plan:{}:{}", step.step_index, tool_idx),
                                },
                                Item::Plan { text: plan },
                                None,
                            ));
                        }
                        continue;
                    }
                    let (item, output) = build_tool_item(&call.name, &args, result);
                    out.push((
                        ItemKey {
                            turn: turn.clone(),
                            item: format!("tool:{}:{}", step.step_index, tool_idx),
                        },
                        item,
                        output,
                    ));
                }
                idx = scan;
            }
            _ => {
                idx += 1;
            }
        }
    }
    out
}

fn decode_tool_args(raw: &BTreeMap<String, Value>) -> BTreeMap<String, Value> {
    raw.iter()
        .map(|(key, value)| {
            let decoded = match value {
                Value::String(text) => serde_json::from_str::<Value>(text)
                    .unwrap_or_else(|_| Value::String(text.clone())),
                other => other.clone(),
            };
            (key.clone(), decoded)
        })
        .collect()
}

fn arg_str<'a>(args: &'a BTreeMap<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| args.get(*key)?.as_str().filter(|s| !s.is_empty()))
}

fn tool_status(result: Option<&RawStep>) -> String {
    match result {
        None => "completed".into(),
        Some(step) if step.error.is_some() || step.status.eq_ignore_ascii_case("ERROR") => {
            "failed".into()
        }
        Some(step) if step.status.eq_ignore_ascii_case("CANCELLED") => "cancelled".into(),
        Some(_) => "completed".into(),
    }
}

fn strip_generic_timestamps(content: &str) -> &str {
    let mut rest = content;
    for prefix in ["Created At: ", "Completed At: "] {
        if let Some(after) = rest.strip_prefix(prefix)
            && let Some((_, tail)) = after.split_once('\n')
        {
            rest = tail;
        }
    }
    rest
}

fn parse_command_result(content: &str) -> (Option<i32>, String) {
    let body = strip_generic_timestamps(content);
    let mut exit_code = None;
    let mut rest = body;
    if let Some(after) = rest.strip_prefix("Command exited with code ")
        && let Some((code_part, tail)) = after.split_once('\n')
    {
        exit_code = code_part.trim_end_matches('.').trim().parse::<i32>().ok();
        rest = tail.trim_start_matches('\n');
    }
    if let Some(after) = rest.strip_prefix("Command output:\n") {
        rest = after;
    } else if let Some(after) = rest.strip_prefix("Command output:") {
        rest = after.trim_start_matches('\n');
    }
    (exit_code, rest.to_owned())
}

fn build_tool_item(
    name: &str,
    args: &BTreeMap<String, Value>,
    result: Option<&RawStep>,
) -> (Item, Option<String>) {
    let status = tool_status(result);
    let raw_output = result.and_then(|step| {
        step.content
            .as_deref()
            .map(strip_generic_timestamps)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                step.error.as_ref().map(|err| {
                    err.as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| err.to_string())
                })
            })
    });

    if name == "run_command"
        && let Some(command) = arg_str(
            args,
            &["CommandLine", "command_line", "commandLine", "command"],
        )
    {
        let (exit_code, aggregated_output) = match result.and_then(|step| step.content.as_deref()) {
            Some(content) => {
                let (code, output) = parse_command_result(content);
                (code, (!output.is_empty()).then_some(output))
            }
            None => (None, raw_output),
        };
        let cwd = arg_str(args, &["Cwd", "WorkingDirectory", "working_dir", "cwd"])
            .map(PathBuf::from)
            .filter(|path| path.is_absolute());
        return (
            Item::CommandExecution {
                cwd,
                command: command.to_owned(),
                status,
                aggregated_output,
                exit_code,
            },
            None,
        );
    }

    if matches!(name, "edit_file" | "write_file")
        && let Some(path) = arg_str(args, &["Path", "path"])
    {
        let changes = build_file_changes(name, path, args);
        if !changes.is_empty() {
            return (Item::FileChange { status, changes }, raw_output);
        }
    }

    let label = match name {
        "read_file" => arg_str(args, &["Path", "path"])
            .map(|path| format!("Read {path}"))
            .unwrap_or_else(|| "Read file".into()),
        _ => arg_str(args, &["toolSummary"])
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Run {name}")),
    };
    (
        Item::ToolCall {
            status,
            tool: label,
        },
        raw_output,
    )
}

fn build_file_changes(name: &str, path: &str, args: &BTreeMap<String, Value>) -> Vec<FileChange> {
    if name == "write_file" {
        if let Some(content) = args.get("Content").and_then(Value::as_str)
            && let Some(change) = wire::diff_change(path, None, content, 1)
        {
            return vec![change];
        }
        return Vec::new();
    }
    let mut changes = Vec::new();
    if let Some(edits) = args.get("Edits").and_then(Value::as_array) {
        for edit in edits {
            if let (Some(target), Some(replacement)) = (
                edit.get("Target").and_then(Value::as_str),
                edit.get("Replacement").and_then(Value::as_str),
            ) && let Some(change) = wire::diff_change(path, Some(target), replacement, 1)
            {
                changes.push(change);
            }
        }
    } else if let (Some(target), Some(replacement)) = (
        args.get("Target").and_then(Value::as_str),
        args.get("Replacement").and_then(Value::as_str),
    ) && let Some(change) = wire::diff_change(path, Some(target), replacement, 1)
    {
        changes.push(change);
    }
    changes
}

/// Extract the operator's text from Antigravity's `USER_INPUT` envelope,
/// stripping `<USER_REQUEST>`, trailing metadata blocks, and OX's
/// `ox://turn-context` header.
pub(super) fn clean_user_input(raw: &str) -> (Option<super::Source>, String) {
    let body = if let Some(after) = raw.strip_prefix("<USER_REQUEST>\n") {
        after
            .split_once("\n</USER_REQUEST>")
            .map_or(after, |(inner, _)| inner)
    } else if let Some(after) = raw.strip_prefix("<USER_REQUEST>") {
        after
            .split_once("</USER_REQUEST>")
            .map_or(after, |(inner, _)| inner)
    } else {
        raw
    };
    let source = body
        .strip_prefix("Content of ox://turn-context:\n")
        .and_then(super::Source::context);
    (source, strip_turn_context(body).trim().to_owned())
}

fn strip_turn_context(body: &str) -> &str {
    let prefix = format!("Content of {}:\n", super::TURN_CONTEXT_URI);
    let Some(mut rest) = body.strip_prefix(&prefix) else {
        return body;
    };
    // First line after `Content of ox://turn-context:` is always OX's sender statement.
    if let Some((_, after)) = rest.split_once('\n') {
        rest = after;
    } else {
        return "";
    }
    // Optional first-turn OX session instructions and pinned memory follow in blank-line-separated blocks.
    loop {
        let trimmed = rest.strip_prefix('\n').unwrap_or(rest);
        if trimmed.starts_with("Use list_ox_hosts to discover paired worker hosts")
            || trimmed.starts_with("Use recall_ox_memory when saved context")
            || trimmed.starts_with("Use list_ox_routines to find routines")
        {
            if let Some((_, after)) = trimmed.split_once('\n') {
                rest = after;
                continue;
            }
            return "";
        }
        if let Some(after_header) = trimmed.strip_prefix("OX memory (pinned):\n") {
            let mut cursor = after_header;
            while cursor.starts_with("- ") {
                if let Some((_, next)) = cursor.split_once('\n') {
                    cursor = next;
                } else {
                    return "";
                }
            }
            rest = cursor;
            continue;
        }
        break;
    }
    rest.trim_start_matches('\n')
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;
    use tempfile::NamedTempFile;

    fn write_jsonl(records: &[Value]) -> NamedTempFile {
        let mut file = NamedTempFile::new().unwrap();
        for record in records {
            writeln!(file, "{}", serde_json::to_string(record).unwrap()).unwrap();
        }
        file.flush().unwrap();
        file
    }

    #[test]
    fn clean_user_input_strips_envelope_and_ox_turn_context() {
        let raw = "<USER_REQUEST>\nContent of ox://turn-context:\nThis message was sent from the OX phone app. This session uses Antigravity on the Google account. For OX settings, run the installed CLI's `ox help settings`.\n\nUse list_ox_hosts to discover paired worker hosts and their capabilities when choosing where to run a worker.\n\nUse recall_ox_memory when saved context could guide the task.\n\nUse list_ox_routines to find routines for this project.\n\nOX memory (pinned):\n- [policy/global] Keep responses short.\nFix the pagination speed\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-12-08T15:00:05+01:00.\n</ADDITIONAL_METADATA>";
        assert_eq!(
            clean_user_input(raw),
            (
                Some(crate::session_message::Source::Person),
                "Fix the pagination speed".into()
            )
        );

        let plain = "<USER_REQUEST>\nPlain question\n</USER_REQUEST>";
        assert_eq!(clean_user_input(plain), (None, "Plain question".into()));
    }

    #[test]
    fn tail_and_older_pages_align_on_turns_and_pair_tools() {
        let mut records = Vec::new();
        for turn in 0..8u64 {
            let base = turn * 4;
            let padding = "x".repeat(400);
            records.push(json!({
                "step_index": base,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "status": "DONE",
                "content": format!("<USER_REQUEST>\nTurn {turn} prompt {padding}\n</USER_REQUEST>")
            }));
            records.push(json!({
                "step_index": base + 1,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "thinking": format!("Thinking on turn {turn}"),
                "tool_calls": [
                    {"name": "run_command", "args": {"CommandLine": format!("\"echo {turn}\"")}},
                    {"name": "update_steps", "args": {"steps": "[{\"title\":\"Step one\",\"status\":\"done\"}]"}}
                ],
                "input_tokens": 100,
                "cache_read_tokens": 50,
                "output_tokens": 25
            }));
            records.push(json!({
                "step_index": base + 2,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "DONE",
                "content": format!("Created At: 2026-12-08T15:00:00+01:00\nCompleted At: 2026-12-08T15:00:01+01:00\nCommand exited with code 0.\n\nCommand output:\n{turn}\n")
            }));
            records.push(json!({
                "step_index": base + 3,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "content": format!("Answer {turn}")
            }));
        }
        let file = write_jsonl(&records);
        let mut pages = Vec::new();
        let tail = read_tail_at(file.path(), "conv-1", 1500)
            .unwrap()
            .expect("tail page");
        assert!(tail.cursor.is_some(), "small window should paginate");
        assert!(tail.usage.is_some());
        let mut cursor = tail.cursor.clone();
        pages.push(tail.items);
        while let Some(c) = cursor {
            let (source, offset) = parse_cursor(&c).unwrap();
            assert_eq!(source, "conv-1");
            let older = read_older_at(file.path(), source, offset, 1500).unwrap();
            cursor = older.cursor;
            pages.push(older.items);
        }
        // Reassemble chronologically into a Transcript using prepend_history_page and verify all 8 turns.
        let mut t = crate::transcript::Transcript::default();
        t.prepend_history_page(pages[0].clone());
        for page in &pages[1..] {
            t.prepend_history_page(page.clone());
        }
        let mut users = Vec::new();
        let mut answers = Vec::new();
        for i in 0..t.len() {
            if let Some(crate::transcript::Row::Message(key)) = t.row(i)
                && let Some(entry) = t.entry(key)
            {
                match &entry.item {
                    Item::UserMessage { content, .. } => {
                        users.push(content[0].text.clone().unwrap());
                    }
                    Item::AgentMessage { text, .. } => answers.push(text.clone()),
                    _ => {}
                }
            }
        }
        assert_eq!(users.len(), 8);
        assert_eq!(answers.len(), 8);
        for turn in 0..8 {
            assert!(users[turn].starts_with(&format!("Turn {turn} prompt")));
            assert_eq!(answers[turn], format!("Answer {turn}"));
        }
    }

    #[test]
    fn cursor_rejects_traversal_and_zero_offset() {
        assert_eq!(encode_cursor("abc", 0), None);
        assert_eq!(encode_cursor("abc", 42).as_deref(), Some("abc:42"));
        assert_eq!(parse_cursor("abc:42"), Some(("abc", 42)));
        assert_eq!(parse_cursor("../etc:42"), None);
        assert_eq!(parse_cursor("abc:0"), None);
    }

    #[test]
    fn decodes_command_exit_codes_and_file_diffs() {
        let records = vec![
            json!({
                "step_index": 0,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "status": "DONE",
                "content": "<USER_REQUEST>\nApply edit and test\n</USER_REQUEST>"
            }),
            json!({
                "step_index": 1,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "tool_calls": [
                    {
                        "name": "edit_file",
                        "args": {
                            "Path": "\"/work/src/lib.rs\"",
                            "Target": "\"fn old() {}\"",
                            "Replacement": "\"fn new() {}\""
                        }
                    },
                    {
                        "name": "run_command",
                        "args": {
                            "CommandLine": "\"cargo test\"",
                            "Cwd": "\"/work\""
                        }
                    }
                ]
            }),
            json!({
                "step_index": 2,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "DONE",
                "content": "Created At: 2026-12-08T15:00:00+01:00\nCompleted At: 2026-12-08T15:00:01+01:00\nApplied 1 edit."
            }),
            json!({
                "step_index": 3,
                "source": "MODEL",
                "type": "GENERIC",
                "status": "ERROR",
                "content": "Created At: 2026-12-08T15:00:01+01:00\nCompleted At: 2026-12-08T15:00:02+01:00\nCommand exited with code 101.\n\nCommand output:\nfailed test\n"
            }),
        ];
        let file = write_jsonl(&records);
        let page = read_tail_at(file.path(), "conv-2", 64 * 1024)
            .unwrap()
            .expect("page");
        assert!(page.cursor.is_none());
        assert_eq!(page.items.len(), 3);
        assert!(matches!(
            &page.items[1].1,
            Item::FileChange { status, changes } if status == "completed" && changes.len() == 1 && changes[0].path == "/work/src/lib.rs"
        ));
        assert!(matches!(
            &page.items[2].1,
            Item::CommandExecution { command, status, exit_code: Some(101), aggregated_output, .. }
                if command == "cargo test" && status == "failed" && aggregated_output.as_deref() == Some("failed test\n")
        ));
    }
}
