//! Stock Codex may return an empty read-only page for an active Guardian even
//! when its own rollout contains completed reviews. Only the local reader can
//! consult that file. Never treat inherited prompts or encrypted model output
//! as messages authored in the Guardian thread.
use super::{
    history::{Turn, TurnPage},
    items::ThreadItem,
    request::HISTORY_LIMIT,
};
use crate::transcript::item::{Content, Item};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{HashSet, VecDeque},
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::Path,
};

const TAIL_BYTES: u64 = 512 * 1024;
const SCAN_BUF: usize = 8 * 1024;

pub(crate) const CURSOR_PREFIX: &str = "ox:guardian:before:";

pub(crate) fn is_guardian(thread: &Value) -> bool {
    guardian_source(
        &thread["source"],
        thread["threadSource"]
            .as_str()
            .or(thread["thread_source"].as_str()),
    )
}

fn guardian_source(source: &Value, thread_source: Option<&str>) -> bool {
    source["subAgent"]["other"] == "guardian"
        || source["subagent"]["other"] == "guardian"
        || matches!(thread_source, Some("guardian_review" | "guardianReview"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    outcome: String,
    risk_level: Option<String>,
    user_authorization: Option<String>,
    rationale: Option<String>,
}

/// Make a structured final decision readable on the normal assistant row.
/// Preserve arbitrary prose and any future decision with unfamiliar fields.
pub(crate) fn format_decision(item: &mut Item) {
    let Item::AgentMessage {
        text,
        is_update: false,
    } = item
    else {
        return;
    };
    let Ok(decision) = serde_json::from_str::<Decision>(text) else {
        return;
    };
    let outcome = match decision.outcome.as_str() {
        "allow" => "Allowed",
        "deny" => "Denied",
        _ => return,
    };
    let mut parts = vec![outcome.to_owned()];
    if let Some(risk) = decision.risk_level {
        parts.push(format!("Risk: {risk}"));
    }
    if let Some(auth) = decision.user_authorization {
        parts.push(format!("User authorization: {auth}"));
    }
    let mut message = parts.join(" · ");
    if let Some(why) = decision.rationale.filter(|s| !s.is_empty()) {
        message.push_str("\n\n");
        message.push_str(&why);
    }
    *text = message;
}

pub(super) fn page_from_api(mut page: TurnPage, before: Option<&str>) -> io::Result<TurnPage> {
    if let Some(before) = before {
        let pos = page
            .data
            .iter()
            .position(|t| t.id == before)
            .ok_or_else(missing_boundary)?;
        page.data.drain(..=pos);
    }
    let more = page.data.len() > HISTORY_LIMIT;
    page.data.truncate(HISTORY_LIMIT);
    page.next_cursor = next_cursor(&page.data, more);
    Ok(page)
}

fn missing_boundary() -> io::Error {
    io::Error::other(
        "Guardian history changed before the previous page. Reopen the session to reload it.",
    )
}

fn next_cursor(rows: &[Turn], more: bool) -> Option<String> {
    rows.last()
        .filter(|_| more)
        .map(|turn| format!("{CURSOR_PREFIX}{}", turn.id))
}

// Projection structs let serde skip large inherited prompts, tool data and
// encrypted reasoning directly from the buffered reader. Never materialize a
// whole JSONL line or its unused fields.
#[derive(Deserialize)]
struct Record<T> {
    #[serde(rename = "type")]
    kind: String,
    payload: T,
}

#[derive(Deserialize)]
struct Header {
    id: String,
    #[serde(default)]
    source: Value,
    #[serde(alias = "threadSource")]
    thread_source: Option<String>,
}

#[derive(Deserialize)]
struct Payload {
    #[serde(rename = "type")]
    kind: Option<String>,
    thread_id: Option<String>,
    turn_id: Option<String>,
    item: Option<Message>,
    turn_attribution: Option<Attribution>,
}

#[derive(Deserialize)]
struct Attribution {
    turn_id: Option<String>,
    turn_trigger: Option<String>,
}

fn journal_turn(recent: &mut VecDeque<Turn>, id: String) -> &mut Turn {
    if let Some(i) = recent.iter().rposition(|turn| turn.id == id) {
        return &mut recent[i];
    }
    if recent.len() > HISTORY_LIMIT {
        recent.pop_front();
    }
    recent.push_back(Turn {
        id,
        status: "inProgress".into(),
        items: vec![],
    });
    recent.back_mut().unwrap()
}

#[derive(Deserialize)]
struct Message {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
    #[serde(default)]
    content: Vec<MessagePart>,
    #[serde(default)]
    summary_text: Vec<String>,
    phase: Option<String>,
}

#[derive(Deserialize)]
struct MessagePart {
    #[serde(rename = "type")]
    kind: Option<String>,
    text: Option<String>,
    path: Option<String>,
}

impl Message {
    fn into_item(self) -> Option<ThreadItem> {
        let id = self.id?;
        let item = match self.kind.as_deref()? {
            "UserMessage" => Item::UserMessage {
                source: None,
                content: self
                    .content
                    .into_iter()
                    .map(|part| Content {
                        text: part.text,
                        path: part.path,
                    })
                    .collect(),
            },
            "AgentMessage" => {
                let text = self
                    .content
                    .into_iter()
                    .filter(|part| part.kind.as_deref() == Some("Text"))
                    .filter_map(|part| part.text)
                    .collect::<Vec<_>>()
                    .join(
                        "
",
                    );
                if text.is_empty() {
                    return None;
                }
                Item::AgentMessage {
                    text,
                    is_update: self.phase.as_deref() == Some("commentary"),
                }
            }
            "Reasoning" => Item::Reasoning {
                summary: self.summary_text,
            },
            _ => return None,
        };
        Some(ThreadItem {
            id,
            item,
            questions: vec![],
        })
    }
}

enum GuardianEvent {
    TaskStarted(String),
    ItemCompleted { turn_id: String, item: ThreadItem },
    TaskComplete(String),
    TurnAborted(String),
}

impl GuardianEvent {
    fn turn_id(&self) -> &str {
        match self {
            Self::TaskStarted(id)
            | Self::ItemCompleted { turn_id: id, .. }
            | Self::TaskComplete(id)
            | Self::TurnAborted(id) => id,
        }
    }
}

/// Find a clean `\n` line boundary strictly before `end` and at or after `floor`,
/// stepping back by at least `window` bytes (doubling if a single line is wider).
fn chunk_start(file: &mut File, floor: u64, end: u64, window: u64) -> io::Result<u64> {
    if end.saturating_sub(floor) <= window {
        return Ok(floor);
    }
    let mut span = window.max(1);
    let mut scanned_to = end;
    let mut buf = [0u8; SCAN_BUF];
    loop {
        let probe = end.saturating_sub(span).max(floor);
        if probe <= floor {
            return Ok(floor);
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

fn parse_guardian_range(
    file: &mut File,
    id: &str,
    start: u64,
    end: u64,
    allow_eof: bool,
) -> io::Result<Vec<GuardianEvent>> {
    if start >= end {
        return Ok(Vec::new());
    }
    file.seek(SeekFrom::Start(start))?;
    let json = serde_json::Deserializer::from_reader(BufReader::new(file.take(end - start)));
    let mut events = Vec::new();
    for record in json.into_iter::<Record<Payload>>() {
        let record = match record {
            Ok(record) => record,
            Err(error) if allow_eof && error.is_eof() => break, // The writer can still be finishing its last record.
            Err(error) => return Err(error.into()),
        };
        if record.kind != "event_msg" {
            continue;
        }
        let event = record.payload;
        let Some(turn_id) = event.turn_id else {
            continue;
        };
        match event.kind.as_deref() {
            Some("task_started")
                if event.turn_attribution.is_some_and(|attribution| {
                    attribution.turn_trigger.as_deref() == Some("guardian_review")
                        && attribution.turn_id.as_deref() == Some(&turn_id)
                }) =>
            {
                events.push(GuardianEvent::TaskStarted(turn_id));
            }
            Some("item_completed") if event.thread_id.as_deref() == Some(id) => {
                if let Some(item) = event.item.and_then(Message::into_item) {
                    events.push(GuardianEvent::ItemCompleted { turn_id, item });
                }
            }
            Some("task_complete") => {
                events.push(GuardianEvent::TaskComplete(turn_id));
            }
            Some("turn_aborted") => {
                events.push(GuardianEvent::TurnAborted(turn_id));
            }
            _ => (),
        }
    }
    Ok(events)
}

fn has_enough_turns(events: &[GuardianEvent], before: Option<&str>) -> bool {
    let mut turns = HashSet::new();
    let cutoff = match before {
        None => events.len(),
        Some(target) => {
            let Some(pos) = events.iter().position(|e| {
                matches!(
                    e,
                    GuardianEvent::TaskStarted(_) | GuardianEvent::ItemCompleted { .. }
                ) && e.turn_id() == target
            }) else {
                return false;
            };
            pos
        }
    };
    for event in &events[..cutoff] {
        if matches!(
            event,
            GuardianEvent::TaskStarted(_) | GuardianEvent::ItemCompleted { .. }
        ) {
            turns.insert(event.turn_id());
            if turns.len() > HISTORY_LIMIT {
                return true;
            }
        }
    }
    false
}

pub(super) fn journal_page(thread: &Value, before: Option<&str>) -> io::Result<TurnPage> {
    let id = thread["id"]
        .as_str()
        .ok_or_else(|| io::Error::other("Guardian thread ID is unavailable"))?;
    let path = thread["path"]
        .as_str()
        .map(Path::new)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::other("Codex did not provide the Guardian rollout path"))?;
    if !path.metadata()?.is_file() {
        return Err(io::Error::other("Guardian rollout is not a file"));
    }
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("Guardian rollout is not a file"));
    }
    let file_len = meta.len();
    let header_end = {
        let mut reader = BufReader::new(&mut file);
        let mut line = Vec::new();
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Guardian rollout header is missing",
            ));
        }
        let header: Record<Header> = serde_json::from_slice(&line)?;
        if header.kind != "session_meta"
            || header.payload.id != id
            || !guardian_source(
                &header.payload.source,
                header.payload.thread_source.as_deref(),
            )
        {
            return Err(io::Error::other(
                "Guardian rollout identity does not match the requested thread",
            ));
        }
        read as u64
    };
    // Read backward from EOF in bounded chunks until we have enough Guardian
    // turns for this page (plus one extra to prove `more`), avoiding scanning
    // multi-megabyte inherited prompt/reasoning prefixes.
    let mut cur_end = file_len;
    let mut collected: Vec<GuardianEvent> = Vec::new();
    while cur_end > header_end {
        let raw_start = chunk_start(&mut file, header_end, cur_end, TAIL_BYTES)?;
        let allow_eof = cur_end == file_len;
        let mut batch = parse_guardian_range(&mut file, id, raw_start, cur_end, allow_eof)?;
        batch.append(&mut collected);
        collected = batch;
        cur_end = raw_start;
        if has_enough_turns(&collected, before) {
            break;
        }
    }
    let mut recent: VecDeque<Turn> = VecDeque::new();
    let mut found = before.is_none();
    for event in collected {
        match event {
            GuardianEvent::TaskStarted(turn_id) => {
                if Some(turn_id.as_str()) == before {
                    found = true;
                    break;
                }
                journal_turn(&mut recent, turn_id);
            }
            GuardianEvent::ItemCompleted { turn_id, item } => {
                if Some(turn_id.as_str()) == before {
                    found = true;
                    break;
                }
                let turn = journal_turn(&mut recent, turn_id);
                if let Some(old) = turn.items.iter_mut().find(|old| old.id == item.id) {
                    *old = item;
                } else {
                    turn.items.push(item);
                }
            }
            GuardianEvent::TaskComplete(turn_id) => {
                if let Some(turn) = recent.iter_mut().rev().find(|turn| turn.id == turn_id) {
                    turn.status = "completed".into();
                }
            }
            GuardianEvent::TurnAborted(turn_id) => {
                if let Some(turn) = recent.iter_mut().rev().find(|turn| turn.id == turn_id) {
                    turn.status = "interrupted".into();
                }
            }
        }
    }
    if !found {
        return Err(missing_boundary());
    }
    let more = recent.len() > HISTORY_LIMIT;
    let data: Vec<_> = recent.into_iter().rev().take(HISTORY_LIMIT).collect();
    Ok(TurnPage {
        next_cursor: next_cursor(&data, more),
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        codex::{
            frame::{Frame, ReplyTarget},
            reply::Reply,
        },
        transcript::{ItemKey, Transcript},
    };
    use serde_json::json;
    use std::io::Write;
    use tempfile::NamedTempFile;

    fn header(id: &str) -> Value {
        json!({"type":"session_meta","payload":{"id":id,"source":{"subagent":{"other":"guardian"}}}})
    }
    fn event(thread: &str, turn: &str, item: Value) -> Value {
        json!({"type":"event_msg","payload":{"type":"item_completed","thread_id":thread,"turn_id":turn,"item":item}})
    }
    fn read(file: &NamedTempFile, before: Option<&str>, turns: Value) -> TurnPage {
        let thread = json!({"id":"review","cwd":"/project","modelProvider":"openai","path":file.path(),"source":{"subAgent":{"other":"guardian"}},"turns":turns});
        let line = serde_json::to_vec(&json!({"id":1,"result":{"thread":thread}})).unwrap();
        let frame = Frame::decode_local_reply(&line, |_| {
            Some(ReplyTarget::GuardianPage {
                before: before.map(str::to_owned),
            })
        })
        .unwrap();
        let Frame::Reply {
            result: Ok(Reply::Read(read, Some(page))),
            ..
        } = frame
        else {
            panic!("guardian page expected: {frame:?}")
        };
        assert!(read.guardian);
        page
    }

    #[test]
    fn verified_guardian_rollout_restores_only_scoped_history_in_pages() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(file, "{}", header("review")).unwrap();
        // Inherited prompts and reasoning can be very large and never constitute a Guardian decision.
        for r in [
            json!({"type":"response_item","payload":{"type":"reasoning","encrypted_content":"x".repeat(2*1024*1024)}}),
            json!({"type":"response_item","payload":{"type":"message","role":"developer","content":[{"text":"inherited"}]}}),
            event(
                "parent",
                "foreign",
                json!({"type":"UserMessage","id":"foreign","content":[{"type":"text","text":"parent prompt"}]}),
            ),
        ] {
            writeln!(file, "{r}").unwrap();
        }
        for n in 0..HISTORY_LIMIT + 2 {
            let turn = n.to_string();
            let question = event(
                "review",
                &turn,
                json!({"type":"UserMessage","id":"question","content":[{"type":"text","text":format!("Question {n}")}]}),
            );
            let answer = event(
                "review",
                &turn,
                json!({"type":"AgentMessage","id":"answer","phase":"final_answer","content":[{"type":"Text","text":r#"{"outcome":"allow","risk_level":"low","user_authorization":"high","rationale":"Synthetic reason"}"#}]}),
            );
            writeln!(file, "{question}\n{answer}\n{answer}").unwrap();
            let status = if n == HISTORY_LIMIT {
                "turn_aborted"
            } else {
                "task_complete"
            };
            writeln!(
                file,
                "{}",
                json!({"type":"event_msg","payload":{"type":status,"turn_id":turn}})
            )
            .unwrap();
        }
        let mut transcript = Transcript::default();
        transcript.guardian_review = true;
        let page = read(&file, None, json!([]));
        assert_eq!(page.data.len(), HISTORY_LIMIT);
        assert_eq!(page.data[0].id, (HISTORY_LIMIT + 1).to_string());
        assert_eq!(page.data[1].status, "interrupted");
        assert_eq!(page.next_cursor.as_deref(), Some("ox:guardian:before:2"));
        for turn in &page.data {
            assert_eq!(turn.items.len(), 2);
            assert!(
                matches!(&turn.items[0].item,Item::UserMessage{content,..} if content[0].text==Some(format!("Question {}",turn.id)))
            );
        }
        transcript.add_history(page).unwrap();
        transcript
            .add_history(read(&file, Some("2"), json!([])))
            .unwrap();
        assert_eq!(transcript.len(), (HISTORY_LIMIT + 2) * 2);
        assert!(!transcript.has_older());
        assert!(
            matches!(&transcript.entry(&ItemKey{turn:"0".into(),item:"answer".into()}).unwrap().item,
            Item::AgentMessage{text,..} if text=="Allowed · Risk: low · User authorization: high\n\nSynthetic reason")
        );
    }

    #[test]
    fn uses_available_api_turns_and_never_substitutes_a_different_journal() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(file, "{}", header("different")).unwrap();
        let page = read(
            &file,
            None,
            json!([{"id":"original","status":"completed","items":[{"id":"user","type":"userMessage","content":[{"text":"Native message"}]}]}]),
        );
        assert_eq!(page.data[0].items[0].id, "user");
        let reference = json!({"id":"review","path":file.path()});
        assert!(journal_page(&reference, None).is_err());
        let folder = tempfile::tempdir().unwrap();
        assert!(journal_page(&json!({"id":"review","path":folder.path()}), None).is_err());
        let mut plain = NamedTempFile::new().unwrap();
        writeln!(plain,"{}",json!({"type":"session_meta","payload":{"id":"review","source":"cli","name":"Guardian review"}})).unwrap();
        assert!(journal_page(&json!({"id":"review","path":plain.path()}), None).is_err());
    }

    #[test]
    fn a_structurally_attributed_guardian_turn_can_be_active_before_its_first_message() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(file, "{}", header("review")).unwrap();
        for (id, trigger) in [("inherited", "user"), ("own", "guardian_review")] {
            writeln!(file,"{}",json!({"type":"event_msg","payload":{"type":"task_started","turn_id":id,"turn_attribution":{"turn_id":id,"turn_trigger":trigger}}})).unwrap();
        }
        let page = read(&file, None, json!([]));
        assert_eq!(page.data.len(), 1);
        assert_eq!(page.data[0].id, "own");
        let mut transcript = Transcript::default();
        transcript.guardian_review = true;
        transcript.verified = true;
        transcript.add_history(page).unwrap();
        assert_eq!(
            transcript.guardian_history_notice(),
            Some("Review in progress. The decision will appear here.")
        );
    }

    #[test]
    fn only_successfully_loaded_empty_guardians_have_the_empty_review_state() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(file, "{}", header("review")).unwrap();
        let mut transcript = Transcript::default();
        transcript
            .add_history(read(&file, None, json!([])))
            .unwrap();
        assert!(!transcript.empty_guardian_history());
        assert_eq!(transcript.guardian_history_notice(), None);
        transcript.guardian_review = true;
        assert!(!transcript.empty_guardian_history());
        transcript.verified = true;
        assert!(transcript.empty_guardian_history());
        assert_eq!(
            transcript.guardian_history_notice(),
            Some("This review has no recorded decision.")
        );
        transcript.loading = true;
        assert_eq!(
            transcript.guardian_history_notice(),
            Some("Loading review history…")
        );
        assert!(!transcript.empty_guardian_history());
        transcript.loading = false;
        transcript.error = Some("unreadable rollout".into());
        assert_eq!(transcript.guardian_history_notice(), None);
        assert!(!transcript.empty_guardian_history());
        transcript.error = None;
        transcript.cursor = Some("older".into());
        assert_eq!(transcript.guardian_history_notice(), None);
        assert!(!transcript.empty_guardian_history());
        transcript.cursor = None;
        transcript.active_turn = Some("pending".into());
        assert_eq!(
            transcript.guardian_history_notice(),
            Some("Review in progress. The decision will appear here.")
        );
        assert!(!transcript.empty_guardian_history());
        transcript.active_turn = None;
        transcript.ready = false;
        assert!(!transcript.empty_guardian_history());
    }

    #[test]
    fn tail_chunking_reads_recent_pages_without_scanning_earlier_megabytes() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(file, "{}", header("review")).unwrap();
        // Put >1 MiB of non-Guardian payload well before the newest HISTORY_LIMIT+2 turns,
        // including an unparseable line deep in the earlier chunk to prove the initial
        // tail page never scans past the newest window.
        writeln!(file, "{{not-json-but-before-tail-window").unwrap();
        for _ in 0..4 {
            writeln!(
                file,
                "{}",
                json!({"type":"response_item","payload":{"type":"reasoning","encrypted_content":"z".repeat(300 * 1024)}})
            )
            .unwrap();
        }
        for n in 0..HISTORY_LIMIT + 2 {
            let turn = format!("t{n}");
            writeln!(
                file,
                "{}",
                event(
                    "review",
                    &turn,
                    json!({"type":"UserMessage","id":"q","content":[{"type":"text","text":format!("Q {n}")}]}),
                )
            )
            .unwrap();
            writeln!(
                file,
                "{}",
                json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":turn}})
            )
            .unwrap();
        }
        let page = read(&file, None, json!([]));
        assert_eq!(page.data.len(), HISTORY_LIMIT);
        assert_eq!(page.data[0].id, format!("t{}", HISTORY_LIMIT + 1));
        assert_eq!(page.next_cursor.as_deref(), Some("ox:guardian:before:t2"));
    }
}
