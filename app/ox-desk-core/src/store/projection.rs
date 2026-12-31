//! Project the authoritative store onto the device protocol. Credentials, process
//! handles and the runtime-specific payload of an approval never leave the owner.
use super::{Connection, Store, ThreadRow, moves::History};
use crate::{
    changed::Changed,
    host_protocol::*,
    transcript::{Entry, ItemKey, Row, Transcript, item::Item},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

fn keys(t: &Transcript) -> impl Iterator<Item = &ItemKey> {
    (0..t.len())
        .filter_map(|index| t.row(index))
        .flat_map(|row| {
            let (first, second) = match row {
                Row::Message(key) => (std::slice::from_ref(key), &[][..]),
                Row::Tools(group) => group.as_slices(),
            };
            first.iter().chain(second)
        })
}
fn item_view(k: &ItemKey, e: &Entry) -> TimelineItem {
    let (role, text, detail) = match &e.item {
        Item::AgentMessage { text, is_update } => {
            ("assistant", text.clone(), json!({"update":is_update}))
        }
        Item::Plan { text } => ("plan", text.clone(), Value::Null),
        Item::UserMessage { content, .. } => (
            "user",
            content
                .iter()
                .filter_map(|p| p.text.as_deref().or(p.path.as_deref()))
                .collect::<Vec<_>>()
                .join("\n"),
            json!(e.item),
        ),
        Item::Reasoning { summary } => ("thinking", summary.join("\n"), json!(e.item)),
        Item::CommandExecution {
            command,
            status,
            aggregated_output,
            exit_code,
            ..
        } => (
            "tool",
            format!(
                "{command}\n{}",
                aggregated_output.as_deref().unwrap_or(&e.output)
            ),
            json!({"item":e.item,"output":e.output,"status":status,"exit":exit_code}),
        ),
        item => {
            let label = match item {
                Item::FileChange { .. } => "File changes",
                Item::AgentOperation { tool, .. }
                | Item::ToolCall { tool, .. }
                | Item::McpToolCall { tool, .. } => tool,
                Item::WebSearch { query } => query,
                Item::Unknown { kind, .. } => kind,
                _ => unreachable!(),
            };
            ("tool", label.into(), json!({"item":item,"output":e.output}))
        }
    };
    TimelineItem {
        turn: k.turn.clone(),
        id: k.item.clone(),
        role: role.into(),
        text,
        detail,
        revision: e.revision,
    }
}
fn timeline_detail(t: &Transcript, prior: Option<&History>) -> Value {
    let mut detail = timeline_detail_without_reviews(t, prior);
    detail["reviews"] = json!(t.reviews);
    detail
}
/// Everything in the detail but the reviews, which hold every loaded turn's diffs.
fn timeline_detail_without_reviews(t: &Transcript, prior: Option<&History>) -> Value {
    let older = t.has_older() || prior.is_some_and(|history| history.previous.is_some());
    json!({"guardian_review":t.is_guardian_review(),"active":t.active_turn(),"last_finished":t.last_finished,"interrupted":t.interrupted,"error":t.error(),"ready":t.is_ready(),"loading":t.is_loading(),"older":older,"access":t.access(),"reviews":null,"usage":t.usage,"command_notice":t.command_notice,"model":t.model,"effort":t.effort,"tier":t.tier,"unread":t.unread()})
}
/// The current full detail (kept on the host for snapshots), plus the merge patch
/// from `previous.detail` to send in `Change::TimelineState` when anything changed.
/// Reviews that `previous` was already built from are moved across instead of being
/// serialized and compared again.
fn next_timeline_detail(
    t: &Transcript,
    prior: Option<&History>,
    previous: &mut Timeline,
    synced_plan_turns: &std::collections::HashSet<&str>,
) -> (Value, Option<Value>) {
    let stamp = t.reviews.stamp();
    if previous.synced.reviews == 0 {
        previous.synced.reviews = stamp;
        let detail = timeline_detail(t, prior);
        let patch = patch::diff(&previous.detail, &detail);
        return (detail, patch);
    }
    let prev_stamp = previous.synced.reviews;
    let mut detail = timeline_detail_without_reviews(t, prior);
    let mut reviews = previous.detail["reviews"].take();
    let reviews_patch = if prev_stamp != stamp {
        previous.synced.reviews = stamp;
        t.reviews
            .diff_since_with_synced_plans(prev_stamp, &mut reviews, synced_plan_turns)
    } else {
        None
    };
    let mut patch = patch::diff(&previous.detail, &detail);
    if let Some(reviews_patch) = reviews_patch {
        match patch.as_mut().and_then(Value::as_object_mut) {
            Some(map) => {
                map.insert("reviews".into(), reviews_patch);
            }
            None => {
                let mut map = serde_json::Map::new();
                map.insert("reviews".into(), reviews_patch);
                patch = Some(Value::Object(map));
            }
        }
    }
    detail["reviews"] = reviews;
    (detail, patch)
}
fn timeline(t: &Transcript, prior: Option<&History>) -> Timeline {
    Timeline {
        items: prior
            .into_iter()
            .flat_map(|history| history.items.iter().cloned())
            .chain(keys(t).filter_map(|k| t.entry(k).map(|e| item_view(k, e))))
            .collect(),
        detail: timeline_detail(t, prior),
        hidden: 0,
        synced: Synced {
            reviews: t.reviews.stamp(),
            items: t.items_stamp(),
            prior: prior.map_or(0, |history| history.items.len()),
        },
    }
}
/// O(1) suffix check when `only_appended_since` guarantees `after` only grew at
/// the end since `before`. Verifies the last 64 bytes of `before` still match.
fn fast_suffix<'a>(after: &'a str, before: &str) -> Option<&'a str> {
    let rest = after.get(before.len()..)?;
    let end = before.len().saturating_sub(64);
    if after.as_bytes()[end..before.len()] == before.as_bytes()[end..] {
        Some(rest)
    } else {
        None
    }
}
fn suffix_since<'a>(after: &'a str, before: &str, only_appended: bool) -> Option<&'a str> {
    if only_appended && let Some(rest) = fast_suffix(after, before) {
        return Some(rest);
    }
    after.strip_prefix(before)
}
/// Bring the host's copy `old` of one item up to `entry`, whose revision differs,
/// and say what a client needs for the same: the text added to a reply/plan/
/// thinking block, what a command or file change printed, or else the item, which
/// goes in `revised`.
fn update_item(
    thread: &str,
    old: &mut TimelineItem,
    k: &ItemKey,
    entry: &Entry,
    out: &mut Vec<Change>,
    revised: &mut Vec<TimelineItem>,
) {
    let only_appended = Transcript::only_appended_since(entry, old.revision);
    let (suffix, target) = if let Item::AgentMessage { text, is_update } = &entry.item
        && old.role == "assistant"
        && old.detail["update"] == *is_update
        && let Some(suffix) = suffix_since(text, &old.text, only_appended)
    {
        old.text.push_str(suffix);
        (suffix, AppendTarget::Reply)
    } else if let Item::Plan { text } = &entry.item
        && old.role == "plan"
        && old.detail.is_null()
        && let Some(suffix) = suffix_since(text, &old.text, only_appended)
    {
        old.text.push_str(suffix);
        (suffix, AppendTarget::Plan)
    } else if let Some(suffix) = printed_since(old, entry, only_appended) {
        if let Value::String(output) = &mut old.detail["item"][COMMAND][AGGREGATED_OUTPUT] {
            output.push_str(suffix);
        }
        old.text.push_str(suffix);
        (suffix, AppendTarget::Output)
    } else if let Some(suffix) = file_delta_since(old, entry, only_appended) {
        if let Value::String(output) = &mut old.detail["output"] {
            output.push_str(suffix);
        }
        (suffix, AppendTarget::File)
    } else if let Some(suffix) = thinking_delta_since(old, entry, only_appended) {
        if let Some(Value::String(last)) = old.detail[REASONING][SUMMARY]
            .as_array_mut()
            .and_then(|parts| parts.last_mut())
        {
            last.push_str(suffix);
        }
        old.text.push_str(suffix);
        (suffix, AppendTarget::Thinking)
    } else {
        let item = item_view(k, entry);
        *old = item.clone();
        revised.push(item);
        return;
    };
    old.revision = entry.revision;
    out.push(Change::Append {
        thread: thread.to_owned(),
        turn: k.turn.clone(),
        id: k.item.clone(),
        text: suffix.to_owned(),
        revision: entry.revision,
        target,
    });
}
/// Where a tool or thinking row's detail keeps streamed fields.
const COMMAND: &str = "CommandExecution";
const AGGREGATED_OUTPUT: &str = "aggregated_output";
const FILE_CHANGE: &str = "FileChange";
const REASONING: &str = "Reasoning";
const SUMMARY: &str = "summary";
/// What a running command printed since `old` was sent, when that is all that
/// changed in it. A build log grows by a line at a time; sending the item again
/// for each line costs the whole log each time.
fn printed_since<'a>(old: &TimelineItem, entry: &'a Entry, only_appended: bool) -> Option<&'a str> {
    let Item::CommandExecution {
        cwd,
        command,
        status,
        aggregated_output: Some(output),
        exit_code,
    } = &entry.item
    else {
        return None;
    };
    let sent = &old.detail["item"][COMMAND];
    let before = sent[AGGREGATED_OUTPUT].as_str()?;
    let same = old.role == "tool"
        && old.text.len() == command.len() + 1 + before.len()
        && old.text.starts_with(command.as_str())
        && old.detail["status"] == *status
        && old.detail["exit"] == json!(exit_code)
        && old.detail["output"] == entry.output
        && sent["cwd"] == json!(cwd)
        && sent["command"] == *command;
    if !same {
        return None;
    }
    suffix_since(output, before, only_appended)
}
/// Streamed output added to an in-progress `FileChange` since `old` was sent.
fn file_delta_since<'a>(
    old: &TimelineItem,
    entry: &'a Entry,
    only_appended: bool,
) -> Option<&'a str> {
    let Item::FileChange { status, changes } = &entry.item else {
        return None;
    };
    if old.role != "tool" || old.text != "File changes" {
        return None;
    }
    let before = old.detail["output"].as_str()?;
    let sent = old.detail["item"].get(FILE_CHANGE)?;
    if only_appended && let Some(suffix) = fast_suffix(&entry.output, before) {
        return Some(suffix);
    }
    if sent["status"] == *status && sent["changes"] == json!(changes) {
        return entry.output.strip_prefix(before);
    }
    None
}
/// Text appended to the last summary part of a `Reasoning` item since `old` was sent.
fn thinking_delta_since<'a>(
    old: &TimelineItem,
    entry: &'a Entry,
    only_appended: bool,
) -> Option<&'a str> {
    let Item::Reasoning { summary } = &entry.item else {
        return None;
    };
    if old.role != "thinking" || summary.is_empty() {
        return None;
    }
    let old_summary = old.detail[REASONING][SUMMARY].as_array()?;
    if old_summary.len() != summary.len() {
        return None;
    }
    let last = summary.len() - 1;
    let before = old_summary[last].as_str()?;
    let after = &summary[last];
    if only_appended && let Some(suffix) = fast_suffix(after, before) {
        return Some(suffix);
    }
    let prefix_same = old_summary[..last]
        .iter()
        .zip(&summary[..last])
        .all(|(old_part, part)| old_part.as_str() == Some(part.as_str()));
    if !prefix_same {
        return None;
    }
    after.strip_prefix(before)
}
/// The items of `t` that come before `sent`, when `sent` is exactly the end of
/// what `t` now holds. Empty when nothing was put in front, or when the rest
/// differs and the comparison below has to decide.
fn earlier_items(t: &Transcript, sent: &[TimelineItem]) -> Vec<TimelineItem> {
    let Some(first) = sent.first() else {
        return Vec::new();
    };
    if keys(t)
        .next()
        .is_none_or(|k| k.turn == first.turn && k.item == first.id)
    {
        return Vec::new();
    }
    let now: Vec<_> = keys(t).filter(|k| t.entry(k).is_some()).collect();
    let Some(added) = now.len().checked_sub(sent.len()).filter(|added| *added > 0) else {
        return Vec::new();
    };
    if !now[added..]
        .iter()
        .zip(sent)
        .all(|(k, old)| k.turn == old.turn && k.item == old.id)
    {
        return Vec::new();
    }
    now[..added]
        .iter()
        .filter_map(|k| t.entry(k).map(|e| item_view(k, e)))
        .collect()
}
// Send the same top-level completions the desktop composer displays. Individual
// sessions can have a different command inventory, particularly Claude skills.
#[derive(serde::Serialize)]
struct ComposerSchema {
    #[serde(flatten)]
    caps: crate::slash::Capabilities,
    choices: Vec<(String, String)>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    goal_choices: Vec<(String, String)>,
}
pub(super) struct CachedCommands {
    caps: crate::slash::Capabilities,
    value: Value,
}

fn capabilities_ptr_eq(a: &crate::slash::Capabilities, b: &crate::slash::Capabilities) -> bool {
    std::sync::Arc::ptr_eq(&a.methods, &b.methods)
        && match (&a.session_commands, &b.session_commands) {
            (Some(x), Some(y)) => std::sync::Arc::ptr_eq(x, y),
            (None, None) => true,
            _ => false,
        }
        && std::sync::Arc::ptr_eq(&a.models, &b.models)
        && std::sync::Arc::ptr_eq(&a.catalog, &b.catalog)
        && a.goals == b.goals
        && a.speed == b.speed
        && a.model == b.model
        && a.tier == b.tier
        && a.provider == b.provider
}

fn composer_schema(caps: crate::slash::Capabilities) -> ComposerSchema {
    let choices = crate::slash::completions("/", &caps);
    let goal_choices = if caps.supports_goal() {
        crate::slash::completions("/goal", &caps)
    } else {
        Vec::new()
    };
    ComposerSchema {
        caps,
        choices,
        goal_choices,
    }
}
/// Locate `id` in `sessions` using `catalog`'s O(1) position index when
/// `sessions` mirrors `catalog.rows` (the normal invariant after snapshot or
/// full refresh), returning `(index, probes)` so tests can verify O(1) lookup.
fn find_projected_session(
    catalog: &super::catalog::Catalog,
    sessions: &[SessionView],
    id: &str,
) -> Option<(usize, usize)> {
    let mut probes = 0usize;
    if let Some(pos) = catalog.position(id) {
        if let Some(row) = sessions.get(pos) {
            probes += 1;
            if row.id == id {
                return Some((pos, probes));
            }
        }
        // Unpublished move writers are filtered out in-order, shifting later
        // rows left by at most `catalog.rows.len() - sessions.len()`.
        let omitted = catalog.rows.len().saturating_sub(sessions.len());
        if omitted > 0 && !sessions.is_empty() {
            let start = pos.saturating_sub(omitted);
            let end = pos.min(sessions.len());
            for (offset, row) in sessions[start..end].iter().enumerate() {
                probes += 1;
                if row.id == id {
                    return Some((start + offset, probes));
                }
            }
        }
    }
    for (idx, row) in sessions.iter().enumerate() {
        probes += 1;
        if row.id == id {
            return Some((idx, probes));
        }
    }
    None
}

impl Store {
    fn scope_status(&self) -> String {
        match self.state() {
            Connection::Connecting => "connecting",
            Connection::Ready => "ready",
            Connection::SignInRequired => "sign_in_required",
            Connection::Closed(_) => "closed",
        }
        .into()
    }
    fn composer_caps(&self, id: Option<&str>, caps: &mut Vec<String>) {
        caps.push("attach_file".into());
        caps.push("mention".into());
        let schema = self.command_caps(id);
        if self.is_antigravity() {
            if self.antigravity_accepts_images(id) {
                caps.push("attach_image".into());
            }
        } else if schema
            .models
            .get(&self.options(id).model)
            .and_then(|m| m.input_modalities.as_ref())
            .is_none_or(|kinds| kinds.iter().any(|kind| kind == "image"))
        {
            caps.push("attach_image".into());
        }
    }
    fn scope_caps(&self) -> Vec<String> {
        let mut caps = vec![crate::host_protocol::OUTBOX_DEDUPE.into()];
        if self.is_opencode() {
            if self.can_send(None) {
                caps.extend(["start".into(), "access".into(), "attach_file".into()]);
                if self.profile.route.runtime == crate::runtime::Runtime::OpenCode {
                    caps.push("attach_image".into());
                }
                caps.push("mention".into());
            }
            return caps;
        }
        if self.can_send(None) {
            caps.extend(["start".into(), "access".into()]);
            self.composer_caps(None, &mut caps);
            if self.has_command_schema() && !self.commands_loading() {
                caps.extend(["model_options".into(), "native_commands".into()]);
            }
        }
        if self.can_edit_thread_metadata() {
            caps.push("edit_metadata".into());
        }
        caps
    }
    // Only the editable text and identity travel back to subscribers. A pasted
    // document or a long diff must not be re-encoded on every state change.
    pub fn queue_detail(
        queues: &std::collections::BTreeMap<String, Vec<crate::mentions::QueuedPrompt>>,
    ) -> std::collections::BTreeMap<&str, Vec<Value>> {
        queues
            .iter()
            .map(|(thread, queue)| {
                (
                    thread.as_str(),
                    queue
                        .iter()
                        .map(|p| {
                            json!({"id":p.id,"text":p.text,"preview":p.preview(),"created_at":p.created_at})
                        })
                        .collect(),
                )
            })
            .collect()
    }
    fn host_detail_without_commands(&self) -> Value {
        let closed = match self.state() {
            Connection::Closed(e) => Some(e),
            _ => None,
        };
        json!({"provider":self.profile.provider,"selected":self.selected(),"error":closed,"notice":self.notice(),
           "prompt_queue":Self::queue_detail(&self.prompt_queues),"starting_default":self.host_start,
           "next_access":self.next_access(),"applied_draft_access":self.applied_access(None),"default_options":self.options(None),"schema":self.has_command_schema(),"loading_commands":self.commands_loading(),
           "commands":null,"usage":self.usage,"archived":self.archived_threads(),"mention":self.mention,
           "palette_query":self.palette_query(),"palette_more":self.palette_has_more(),"palette_error":self.palette_search_error(),"palette_rows":self.palette_rows(),
           "more":self.has_more(),"next_sending":self.sending(None),"author":self.runtime_name(),"access_choices":crate::runtime::Access::choices(self.profile.route.runtime)})
    }
    fn with_cached_scope_commands<R>(&self, f: impl FnOnce(&Value) -> R) -> R {
        let caps = self.command_caps(None);
        let mut cache = self.commands_cache.lock().unwrap();
        let entry = match cache.as_ref() {
            Some(cached) if capabilities_ptr_eq(&cached.caps, &caps) => cached,
            _ => {
                let value =
                    serde_json::to_value(composer_schema(caps.clone())).unwrap_or(Value::Null);
                cache.insert(CachedCommands { caps, value })
            }
        };
        f(&entry.value)
    }
    fn host_detail(&self) -> Value {
        let mut detail = self.host_detail_without_commands();
        detail["commands"] = self.with_cached_scope_commands(Clone::clone);
        detail
    }
    fn host_asks(&self) -> Vec<AskView> {
        self.asks()
            .iter()
            .map(|a| AskView {
                command: a.command.clone(),
                id: a.id.clone(),
                token: String::new(),
                thread: a.thread.clone(),
                turn: a.turn.clone(),
                item: a.item.clone(),
                choice_details: a.decisions().iter().map(|v| v.detail.clone()).collect(),
                title: a.title().into(),
                detail: a.detail.clone(),
                choices: a.decisions().iter().map(|v| v.label.clone()).collect(),
                questions: a.questions.clone(),
                // Core does not know workers; the host decorates a held row.
                held_for_parent: false,
                lock_screen: a.lock_screen(),
                changes: self.ask_file_changes(a),
                secret: a.secret.as_deref().cloned(),
            })
            .collect()
    }
    /// The file changes of the item an ask names, from this store's own transcript.
    fn ask_file_changes(&self, a: &crate::asks::Ask) -> Vec<AskChange> {
        let (Some(thread), Some(turn), Some(item)) = (&a.thread, &a.turn, &a.item) else {
            return Vec::new();
        };
        let key = crate::transcript::ItemKey {
            turn: turn.clone(),
            item: item.clone(),
        };
        match self.transcript(thread).and_then(|t| t.entry(&key)) {
            Some(Entry {
                item: Item::FileChange { changes, .. },
                ..
            }) => changes
                .iter()
                .map(|c| AskChange {
                    path: c.path.clone(),
                    diff: c.diff.to_string(),
                })
                .collect(),
            _ => Vec::new(),
        }
    }
    fn session_view(&self, r: &ThreadRow) -> SessionView {
        if self.is_opencode() {
            return self.opencode_session_view(r);
        }
        let id = r.id.as_str();
        let t = self.transcript(id);
        let running = t.is_some_and(|t| t.active_turn().is_some());
        let mut caps = vec![
            "open".to_owned(),
            crate::host_protocol::PROMPT_QUEUE_CAPABILITY.into(),
            crate::host_protocol::FLEET_CAPABILITY.into(),
            crate::host_protocol::EVIDENCE_BOARD_CAPABILITY.into(),
            crate::host_protocol::SIDE_CHAT_CAPABILITY.into(),
            crate::host_protocol::REVIEW_GUIDE_CAPABILITY.into(),
            crate::host_protocol::EXECUTION_PLANNER_CAPABILITY.into(),
            crate::host_protocol::MEMORY_FRESHNESS_CAPABILITY.into(),
            crate::host_protocol::PORTABLE_TASK_CAPABILITY.into(),
            crate::host_protocol::OUTBOX_DEDUPE.into(),
        ];
        let status = {
            if self.can_send(Some(id)) {
                caps.push(if running { "steer" } else { "send" }.into());
                self.composer_caps(Some(id), &mut caps);
            } else if self.can_resume_send(id) {
                // An ended thread keeps its composer: a send reopens it, so what the
                // composer could attach before the reap stays attachable.
                caps.push("send".into());
                self.composer_caps(Some(id), &mut caps);
            }
            if running {
                caps.push("stop".into());
            }
            if self.is_native_live(id) {
                caps.push("native_live".into());
            }
            if self.has_live_session(id) {
                caps.push("end".into());
            } else if self.is_ended(id) {
                caps.push("ended".into());
            }
            if (self.can_send(Some(id)) || self.can_configure_saved_claude(id))
                && self.has_command_schema()
                && !self.commands_loading()
            {
                caps.push("native_commands".into());
                if !self.changing_options(id)
                    && (self.is_session_scoped()
                        || self
                            .command_caps(Some(id))
                            .methods
                            .contains("thread/settings/update"))
                {
                    caps.push("model_options".into());
                }
            }
            if self.is_antigravity()
                && !running
                && self.can_send(Some(id))
                && !self.command_caps(Some(id)).models.is_empty()
            {
                caps.push("model_options".into());
            }
            if r.parent_thread_id.is_none() && self.can_change_access(id) {
                caps.push("access".into());
                if self.can_queue_access(id) {
                    caps.push("queue_access".into());
                }
            }
            if self.can_manage_thread(id) {
                caps.push("fork".into());
                if self.can_edit_thread_metadata() {
                    // Codex accepts a rename from a non-owner but refuses Archive.
                    if !self.is_native_live(id) {
                        caps.push("archive".into());
                    }
                    caps.push("rename".into());
                }
            }
            if self.can_generate_title(id) {
                caps.push("generate_title".into());
            }
            if self.is_native_live(id) {
                "native_live"
            } else if self.asks().iter().any(|a| a.thread.as_deref() == Some(id)) {
                "needs_input"
            } else if running || r.status.as_ref().is_some_and(|s| s.kind == "active") {
                "running"
            } else if t.and_then(|t| t.error()).is_some()
                || r.status.as_ref().is_some_and(|s| s.kind == "systemError")
            {
                "failed"
            } else {
                "idle"
            }
        };
        let resume_access = self.claude_resume_access(id).or_else(|| {
            (self.is_session_scoped()
                && self.moved_history.contains_key(id)
                && !self.has_live_session(id))
            .then(|| t.and_then(|transcript| transcript.access()))
            .flatten()
        });
        let detail = json!({"row":r,"worker":r.worker,"unread":r.unread,"order":r.activity_order.to_string(),"generated":r.generated_title,
            "owned":t.is_some(),"native_live":self.is_native_live(id).then(||self.native_app()),"changing":self.changing_options(id),"terminal":self.in_terminal(id),"sending":self.sending(Some(id)),
            "route":self.thread_route(Some(id)),"options":t.map(|_|self.options(Some(id))),"access":self.applied_access(Some(id)),"queued_access":self.queued_access(id),"resume_access":resume_access,"requested_resume_access":self.requested_resume_access.get(id),"restored_draft":self.restored_drafts.get(id).and_then(|restores| restores.last()),"command_caps":((self.is_session_scoped() || self.is_antigravity()) && t.is_some()).then(||composer_schema(self.command_caps(Some(id))))});
        let mut detail = detail;
        if let Some(restores) = self.restored_drafts.get(id).filter(|r| r.len() > 1) {
            detail["restored_drafts"] = json!(restores);
        }
        if self.is_antigravity() {
            detail["access_choices"] = json!(self.antigravity_access_choices(id));
            let results = self.antigravity_image_results(id);
            if let Some(latest) = results.last() {
                detail["image_result"] = json!(latest);
                if results.len() > 1 {
                    detail["image_results"] = json!(results);
                }
            }
        }
        if let Some(attachment) = self.memory_attachments.get(id) {
            detail["memory_attachment"] = json!(attachment);
        }
        if let Some(activity) = self.memory_activity.get(id) {
            detail["memory_activity"] = crate::memory::project_activity(activity);
        }
        if let Some(result) = self.last_result(id) {
            detail["last_result"] = json!(result);
        }
        self.session_mission_projection(id, t)
            .stamp_into_detail(&mut detail);
        let mut view = SessionView {
            id: r.id.clone(),
            title: r.title().into(),
            parent: r.parent_thread_id.clone(),
            status: status.into(),
            updated_at: r.updated_at,
            capabilities: caps,
            detail,
        };
        self.apply_host_annotation(&mut view);
        view
    }

    pub(super) fn session_mission_projection(
        &self,
        id: &str,
        transcript: Option<&Transcript>,
    ) -> crate::mission_control::SessionMissionProjection {
        use crate::mission_control::{SessionMissionProjection, SessionWaitingKind};

        let waiting_kind = self
            .asks()
            .iter()
            .find(|ask| ask.thread.as_deref() == Some(id))
            .map(|ask| {
                if !ask.questions.is_empty() && ask.secret_prompt().is_none() {
                    SessionWaitingKind::Question
                } else {
                    SessionWaitingKind::Approval
                }
            });
        let (diff_summary, transcript_screenshots) = transcript
            .map(|t| t.mission_diff_and_screenshots(self.last_result(id)))
            .unwrap_or((None, false));
        let antigravity_screenshots =
            self.is_antigravity() && !self.antigravity_image_results(id).is_empty();
        SessionMissionProjection {
            waiting_kind,
            diff_summary,
            has_screenshots: transcript_screenshots || antigravity_screenshots,
        }
    }

    pub(super) fn apply_host_annotation(&self, view: &mut SessionView) {
        if let Some((parent, extra)) = self.host_annotations.get(&view.id) {
            if parent.is_some() || extra["origin"].is_object() {
                view.parent.clone_from(parent);
            }
            if let (Some(target), Some(fields)) = (view.detail.as_object_mut(), extra.as_object()) {
                target.extend(fields.iter().map(|(k, v)| (k.clone(), v.clone())));
            }
        }
    }

    /// The alert for the turn `t` just finished, unless it is a child's failure.
    fn finish_note(&self, id: &str, t: &Transcript) -> Option<Change> {
        // The turn's own recorded result decides the alert. `error` is a
        // sticky banner that an unrelated request or an earlier turn can
        // still hold when this turn completed or was stopped.
        let failed = t
            .last_result
            .as_ref()
            .filter(|result| Some(result.turn.as_str()) == t.last_finished())
            .is_some_and(|result| result.outcome == SessionOutcome::Failed);
        // A child thread's failure is delivered to the parent agent as a
        // tool result; the parent's own turn is what the operator hears
        // about, so the child raises no failure alert of its own.
        let reports_to_parent = self
            .catalog_row(id)
            .is_some_and(|row| row.parent_thread_id.is_some());
        if failed && reports_to_parent {
            return None;
        }
        let (event, text) = if failed {
            (
                NotificationKind::Failed,
                t.error().map(detail_line).unwrap_or_default(),
            )
        } else {
            (NotificationKind::Finished, finished_excerpt(t))
        };
        Some(self.note(
            id,
            event,
            event == NotificationKind::Finished && t.finished_goal(),
            text,
            None,
        ))
    }

    pub fn host_snapshot(&self, scope: &Scope) -> ScopeState {
        ScopeState {
            scope: scope.clone(),
            connection: self.scope_status(),
            capabilities: self.scope_caps(),
            sessions: self
                .threads()
                .iter()
                .filter(|row| !self.move_writer_is_unpublished(&row.id))
                .map(|r| self.session_view(r))
                .collect(),
            asks: self.host_asks(),
            transcripts: self
                .transcripts
                .iter()
                .filter(|(id, _)| !self.move_writer_is_unpublished(id))
                .map(|(id, t)| (id.clone(), timeline(t, self.moved_history.get(id))))
                .collect::<BTreeMap<_, _>>(),
            detail: self.host_detail(),
            synced: ScopeSynced {
                catalog: self.catalog.stamp(),
                unpublished: self.unpublished_stamp,
            },
        }
    }
    pub fn host_project(
        &self,
        _scope: &Scope,
        changed: &Changed,
        state: &mut ScopeState,
    ) -> Vec<Change> {
        self.host_project_rows(changed, state, |_| Ok::<_, std::convert::Infallible>(()))
            .unwrap()
    }

    /// Include host-owned row metadata in the comparison before emitting a delta.
    pub fn host_project_rows<E>(
        &self,
        changed: &Changed,
        state: &mut ScopeState,
        mut decorate: impl FnMut(&mut SessionView) -> Result<(), E>,
    ) -> Result<Vec<Change>, E> {
        let mut out = Vec::new();
        let mut ask_dirty_threads: Vec<String> = Vec::new();
        let scopes_changed = changed.surfaces() != 0;
        if scopes_changed {
            let mut detail = self.host_detail_without_commands();
            let prev_commands = state.detail["commands"].take();
            let (next_commands, commands_patch) = self.with_cached_scope_commands(|cached| {
                if prev_commands == *cached {
                    (prev_commands, None)
                } else {
                    let diff = patch::diff(&prev_commands, cached);
                    (cached.clone(), diff)
                }
            });
            let capabilities = self.scope_caps();
            let connection = self.scope_status();
            let mut patch = patch::diff(&state.detail, &detail);
            if let Some(commands_patch) = commands_patch {
                match patch.as_mut().and_then(Value::as_object_mut) {
                    Some(map) => {
                        map.insert("commands".into(), commands_patch);
                    }
                    None => {
                        let mut map = serde_json::Map::new();
                        map.insert("commands".into(), commands_patch);
                        patch = Some(Value::Object(map));
                    }
                }
            }
            detail["commands"] = next_commands;
            if patch.is_some()
                || connection != state.connection
                || capabilities != state.capabilities
            {
                state.detail = detail;
                state.capabilities = capabilities.clone();
                state.connection = connection.clone();
                out.push(Change::State {
                    detail: patch.unwrap_or_else(|| json!({})),
                    connection,
                    capabilities,
                });
            } else {
                state.detail["commands"] = detail["commands"].take();
            }
            let asks = self.host_asks();
            if asks.len() != state.asks.len()
                || asks.iter().zip(&state.asks).any(|(a, b)| {
                    a.id != b.id
                        || a.thread != b.thread
                        || a.command != b.command
                        || a.choices != b.choices
                        || a.questions != b.questions
                        || a.detail != b.detail
                        || a.lock_screen != b.lock_screen
                        || a.changes != b.changes
                })
            {
                for ask in state.asks.iter().chain(&asks) {
                    if let Some(thread) = ask.thread.as_ref()
                        && !ask_dirty_threads.iter().any(|t| t == thread)
                    {
                        ask_dirty_threads.push(thread.clone());
                    }
                }
                for ask in &asks {
                    if !state.asks.iter().any(|a| a.id == ask.id)
                        && let Some(thread) = ask.thread.as_ref()
                    {
                        let (event, detail) = if ask.questions.is_empty() {
                            (NotificationKind::Approval, approval_detail(ask))
                        } else {
                            (NotificationKind::Question, question_detail(ask))
                        };
                        let approval = (event == NotificationKind::Approval)
                            .then(|| approval_ref(ask))
                            .flatten();
                        out.push(self.note(thread, event, false, detail, approval));
                    }
                }
                state.asks = asks.clone();
                out.push(Change::Asks { asks });
            }
        }
        let catalog_stamp = self.catalog.stamp();
        let unpublished_stamp = self.unpublished_stamp;
        let refresh_sessions = changed.affects_all_sessions()
            || state.synced.catalog != catalog_stamp
            || state.synced.unpublished != unpublished_stamp;
        if refresh_sessions {
            let previous_results: HashMap<_, _> = state
                .sessions
                .iter()
                .filter_map(|row| row.detail.get("last_result").map(|r| (&row.id, r)))
                .collect();
            let sessions: Vec<_> = self
                .threads()
                .iter()
                .filter(|row| !self.move_writer_is_unpublished(&row.id))
                .map(|r| {
                    let mut row = self.session_view(r);
                    if let Some(previous) = previous_results.get(&row.id) {
                        carry_result(&mut row, previous);
                    }
                    decorate(&mut row)?;
                    Ok(row)
                })
                .collect::<Result<_, E>>()?;
            if sessions != state.sessions {
                out.extend(session_changes(&state.sessions, &sessions));
                state.sessions = sessions;
            }
            state.synced.catalog = catalog_stamp;
            state.synced.unpublished = unpublished_stamp;
        } else {
            let mut single_rows: Vec<&str> = changed
                .dirty_catalog_rows()
                .iter()
                .map(String::as_str)
                .collect();
            for id in &ask_dirty_threads {
                if !single_rows.iter().any(|existing| existing == &id.as_str()) {
                    single_rows.push(id.as_str());
                }
            }
            for id in single_rows {
                if self.move_writer_is_unpublished(id) {
                    continue;
                }
                if let Some(row) = self.catalog_row(id) {
                    if let Some((idx, _)) =
                        find_projected_session(&self.catalog, &state.sessions, id)
                    {
                        let prev = &mut state.sessions[idx];
                        let mut next = self.session_view(row);
                        carry_result(&mut next, &prev.detail["last_result"]);
                        decorate(&mut next)?;
                        if next != *prev {
                            *prev = next.clone();
                            out.push(Change::Session { session: next });
                        }
                    } else {
                        let mut next = self.session_view(row);
                        decorate(&mut next)?;
                        state.sessions.push(next.clone());
                        out.push(Change::Session { session: next });
                    }
                }
            }
        }
        for id in changed.dirty_threads() {
            if self.move_writer_is_unpublished(id) {
                if state.transcripts.remove(id).is_some() {
                    out.push(Change::Retired { thread: id.clone() });
                }
                continue;
            }
            let prior = self.moved_history.get(id);
            let Some(t) = self.transcript(id) else {
                if state.transcripts.remove(id).is_some() {
                    out.push(Change::Retired { thread: id.clone() });
                }
                continue;
            };
            if !refresh_sessions
                && !changed.catalog_row_dirty(id)
                && !ask_dirty_threads.iter().any(|t| t == id)
                && (changed.session_row_dirty(id)
                    || t.usage.is_some()
                    || !state.transcripts.contains_key(id))
                && let Some(row) = self.catalog_row(id)
                && let Some((idx, _)) = find_projected_session(&self.catalog, &state.sessions, id)
            {
                let prev = &mut state.sessions[idx];
                let mut next = self.session_view(row);
                carry_result(&mut next, &prev.detail["last_result"]);
                decorate(&mut next)?;
                if next != *prev {
                    *prev = next.clone();
                    out.push(Change::Session { session: next });
                }
            }
            let Some(previous) = state.transcripts.get_mut(id) else {
                let timeline = timeline(t, prior);
                // A turn on a thread this scope has not projected yet can finish before the
                // first projection sees its transcript, so no later change
                // would ever carry its alert. Only a completion this host
                // watched live counts; a history read, whatever harness, never sets one.
                if t.live_result.is_some() && t.live_result.as_deref() == t.last_finished() {
                    out.extend(self.finish_note(id, t));
                }
                state.transcripts.insert(id.clone(), timeline.clone());
                out.push(Change::Transcript {
                    thread: id.clone(),
                    timeline,
                });
                continue;
            };
            if changed.replaced_threads().contains(id) {
                // A reread can correct text with the same message ID and revision.
                let current = timeline(t, prior);
                if *previous != current {
                    *previous = current.clone();
                    out.push(Change::Transcript {
                        thread: id.clone(),
                        timeline: current,
                    });
                } else {
                    previous.synced = current.synced;
                }
                t.items_read();
                continue;
            }
            let prior_items = prior.map_or(0, |history| history.items.len());
            let mut items = Vec::new();
            let mut revised = Vec::new();
            let mut item_changes = Vec::new();
            let listed = t.items_changed_since(previous.synced.items).filter(|_| {
                previous.synced.prior == prior_items && previous.items.len() >= prior_items
            });
            previous.synced.items = t.items_stamp();
            previous.synced.prior = prior_items;
            t.items_read();
            if let Some(changed) = listed {
                // Only these changed, or were added at the end. A streamed reply
                // touches its own item, which is at or near the end.
                for k in &changed {
                    let Some(entry) = t.entry(k) else {
                        continue;
                    };
                    match previous.items[prior_items..]
                        .iter_mut()
                        .rfind(|old| old.turn == k.turn && old.id == k.item)
                    {
                        Some(old) if old.revision != entry.revision => {
                            update_item(id, old, k, entry, &mut item_changes, &mut revised)
                        }
                        Some(_) => (),
                        None => {
                            let item = item_view(k, entry);
                            previous.items.push(item.clone());
                            items.push(item);
                        }
                    }
                }
            } else {
                let mut count = prior_items;
                let mut reset = false;
                // A page of earlier history puts new items in front of the ones already
                // sent. Send that page alone; the items after it are compared below.
                // A client puts such a page in front of everything it holds, which is
                // the wrong place after a moved thread's archived source history.
                let earlier = if prior_items == 0 {
                    earlier_items(t, &previous.items)
                } else {
                    Vec::new()
                };
                if !earlier.is_empty() {
                    previous.items.splice(0..0, earlier.iter().cloned());
                    item_changes.push(Change::Earlier {
                        thread: id.clone(),
                        items: earlier,
                    });
                }
                for k in keys(t) {
                    let Some(entry) = t.entry(k) else {
                        continue;
                    };
                    match previous.items.get_mut(count) {
                        Some(old) if old.turn != k.turn || old.id != k.item => {
                            reset = true;
                            break;
                        }
                        Some(old) if old.revision != entry.revision => {
                            update_item(id, old, k, entry, &mut item_changes, &mut revised)
                        }
                        Some(_) => (),
                        None => {
                            let item = item_view(k, entry);
                            previous.items.push(item.clone());
                            items.push(item);
                        }
                    }
                    count += 1;
                }
                if reset || count < previous.items.len() {
                    let timeline = timeline(t, prior);
                    if previous.detail["last_finished"] != timeline.detail["last_finished"]
                        && !timeline.detail["last_finished"].is_null()
                    {
                        out.extend(self.finish_note(id, t));
                    }
                    *previous = timeline.clone();
                    out.push(Change::Transcript {
                        thread: id.clone(),
                        timeline,
                    });
                    continue;
                }
            }
            let mut synced_plan_turns: std::collections::HashSet<&str> =
                std::collections::HashSet::new();
            if items.len() <= TAIL_ITEMS {
                for change in &item_changes {
                    if let Change::Append {
                        turn,
                        target: AppendTarget::Plan,
                        text,
                        ..
                    } = change
                        && t.reviews.sync_appended_plan_text(
                            turn,
                            text,
                            &mut previous.detail["reviews"],
                        )
                    {
                        synced_plan_turns.insert(turn.as_str());
                    }
                }
            }
            let (detail, wire_detail) =
                next_timeline_detail(t, prior, previous, &synced_plan_turns);
            if previous.detail["last_finished"] != detail["last_finished"]
                && !detail["last_finished"].is_null()
            {
                out.extend(self.finish_note(id, t));
            }
            previous.detail = detail;
            push_items(&mut item_changes, id, revised, items, previous);
            if let Some(wire_detail) = wire_detail {
                out.push(Change::TimelineState {
                    thread: id.clone(),
                    detail: wire_detail,
                });
            }
            out.extend(item_changes);
        }
        Ok(out)
    }
    fn note(
        &self,
        thread: &str,
        event: NotificationKind,
        goal_reached: bool,
        detail: String,
        approval: Option<ApprovalRef>,
    ) -> Change {
        let title = self
            .catalog_row(thread)
            .and_then(|r| r.name.as_ref().or(r.generated_title.as_ref()))
            .map_or("OX session", String::as_str);
        Change::Notification {
            thread: thread.into(),
            title: title.into(),
            event,
            goal_reached,
            detail,
            approval,
        }
    }
}

/// The changes for items sent before and for items new to clients, when there are any.
/// More new items than a tail holds (a history read into a thread opened empty) go out
/// as the whole timeline `now`, which a client is sent as its tail.
fn push_items(
    out: &mut Vec<Change>,
    thread: &str,
    revised: Vec<TimelineItem>,
    items: Vec<TimelineItem>,
    now: &Timeline,
) {
    if items.len() > TAIL_ITEMS {
        out.push(Change::Transcript {
            thread: thread.to_owned(),
            timeline: now.clone(),
        });
        return;
    }
    if !revised.is_empty() {
        out.push(Change::Revised {
            thread: thread.to_owned(),
            items: revised,
        });
    }
    if !items.is_empty() {
        out.push(Change::Items {
            thread: thread.to_owned(),
            items,
        });
    }
}

/// Longest notification detail, in characters, including the ellipsis.
const DETAIL_CHARS: usize = 240;

/// One bounded display line: control characters become spaces, runs of
/// whitespace collapse, and anything past `DETAIL_CHARS` ends in an ellipsis.
fn detail_line(text: &str) -> String {
    let line = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>();
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= DETAIL_CHARS {
        return line;
    }
    let mut cut: String = line.chars().take(DETAIL_CHARS - 1).collect();
    cut.push('…');
    cut
}

/// The ask's title and what it asks to run: the command when there is one,
/// otherwise the first non-empty line of its detail.
fn approval_detail(ask: &AskView) -> String {
    let what = match &ask.command {
        Some(command) => command.command.as_str(),
        None => ask
            .detail
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or_default(),
    };
    detail_line(
        &[ask.title.as_str(), what]
            .into_iter()
            .filter(|part| !part.trim().is_empty())
            .collect::<Vec<_>>()
            .join(": "),
    )
}

/// The approval an alert of this ask answers: its id and the pair the host
/// validated for it. Absent when the ask has no proven allow-once and deny pair.
fn approval_ref(ask: &AskView) -> Option<ApprovalRef> {
    let decisions = ask
        .lock_screen?
        .validate(ask.choices.len(), ask.questions.len())?;
    Some(ApprovalRef {
        id: ask.id.clone(),
        decisions,
        // Only the host knows the token; it fills the reference before sending.
        reference: String::new(),
    })
}

fn question_detail(ask: &AskView) -> String {
    ask.questions
        .first()
        .map(|question| detail_line(&question.question))
        .unwrap_or_default()
}

/// The last assistant message of the turn that just finished, if the transcript
/// holds it.
fn finished_excerpt(t: &Transcript) -> String {
    let Some(turn) = t.last_finished() else {
        return String::new();
    };
    keys(t)
        .filter(|key| key.turn == turn)
        .filter_map(|key| match &t.entry(key)?.item {
            Item::AgentMessage { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .last()
        .map(detail_line)
        .unwrap_or_default()
}

// A reopen can replace the runtime's transcript while the catalog remains live.
// Retain the last result and its original timestamp across catalog refreshes.
fn carry_result(row: &mut SessionView, previous: &Value) {
    if !previous.is_null()
        && (row.detail["last_result"].is_null()
            || row.detail["last_result"]["turn"] == previous["turn"])
    {
        row.detail["last_result"] = previous.clone();
    }
}

/// The changes that turn `old` into `new`. A page of older threads only appends
/// rows, so when every old row keeps its place, send just the appended and
/// edited rows: each client inserts an unknown row at the end, in order. Any
/// other change (a removal or a reorder) sends the whole list. Re-sending the
/// whole list for every page made catalog traffic grow with the square of its
/// length, tens of megabytes for 5,000 threads. A desktop that fell behind
/// reloaded its catalog from the first page and paged everything again (the
/// G6 gate's intermittent failure).
fn session_changes(old: &[SessionView], new: &[SessionView]) -> Vec<Change> {
    let appended_only = new.len() >= old.len()
        && old
            .iter()
            .zip(new)
            .all(|(before, after)| before.id == after.id);
    if !appended_only || old.is_empty() {
        return vec![Change::Sessions {
            sessions: new.to_vec(),
        }];
    }
    new.iter()
        .enumerate()
        .filter(|(i, row)| old.get(*i) != Some(*row))
        .map(|(_, row)| Change::Session {
            session: row.clone(),
        })
        .collect()
}

#[cfg(test)]
mod session_change_tests {
    use super::*;
    use crate::actions::Action;

    fn row(id: &str, title: &str) -> SessionView {
        SessionView {
            id: id.into(),
            title: title.into(),
            parent: None,
            updated_at: 0,
            status: "idle".into(),
            capabilities: vec![],
            detail: serde_json::Value::Null,
        }
    }

    #[test]
    fn streaming_text_does_not_republish_a_decorated_session_row() {
        use crate::{links::codex, runtime::Route, store::Profile, transcript::DeltaTarget};
        let scope = Scope {
            project: "/test".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let link =
            codex::Link::from_command(std::process::Command::new("/bin/cat"), |_| {}).unwrap();
        let mut store = Store::open(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: "openai".into(),
            },
            link,
        )
        .unwrap();
        store.catalog.insert(
            serde_json::from_value(json!({
                "id":"lead","cwd":scope.project,"modelProvider":"openai","name":"Project lead",
            }))
            .unwrap(),
        );
        let transcript = store.transcripts.entry("lead".into()).or_default();
        transcript.ready = true;
        transcript.verified = true;
        transcript.observe_delta(
            "turn".into(),
            "reply".into(),
            DeltaTarget::Agent,
            "First".into(),
        );
        let mut state = store.host_snapshot(&scope);
        let decorate = |row: &mut SessionView| {
            row.capabilities.push("move_session".into());
            row.detail["logical_session_id"] = json!("existing-move");
            Ok::<_, std::convert::Infallible>(())
        };
        let mut catalog = Changed::default();
        catalog.mark(Changed::THREADS);
        store
            .host_project_rows(&catalog, &mut state, decorate)
            .unwrap();
        let transcript = store.transcripts.get_mut("lead").unwrap();
        transcript.observe_delta(
            "turn".into(),
            "reply".into(),
            DeltaTarget::Agent,
            " more".into(),
        );
        let mut streaming = Changed::default();
        streaming.transcript("lead");
        let changes = store
            .host_project_rows(&streaming, &mut state, decorate)
            .unwrap();
        assert!(matches!(changes.as_slice(), [Change::Append { text, .. }] if text == " more"));
        assert!(
            state.sessions[0]
                .capabilities
                .iter()
                .any(|cap| cap == "move_session")
        );
    }

    fn lead_store() -> (Store, Scope) {
        use crate::{links::codex, runtime::Route, store::Profile};
        let scope = Scope {
            project: "/test".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let link =
            codex::Link::from_command(std::process::Command::new("/bin/cat"), |_| {}).unwrap();
        let mut store = Store::open(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: "openai".into(),
            },
            link,
        )
        .unwrap();
        store.catalog.insert(
            serde_json::from_value(json!({
                "id":"lead","cwd":scope.project,"modelProvider":"openai","name":"Project lead",
            }))
            .unwrap(),
        );
        let transcript = store.transcripts.entry("lead".into()).or_default();
        transcript.ready = true;
        transcript.verified = true;
        (store, scope)
    }
    fn project_lead(store: &mut Store, state: &mut ScopeState) -> Vec<Change> {
        let mut changed = Changed::default();
        changed.transcript("lead");
        store
            .host_project_rows(&changed, state, |_| Ok::<_, std::convert::Infallible>(()))
            .unwrap()
    }
    /// The rows and items a client shows after the host's changes, in order.
    fn shown(t: &Transcript) -> Vec<(usize, String, String, String, String)> {
        (0..t.len())
            .flat_map(|row| {
                let keys: Vec<_> = match t.row(row).unwrap() {
                    Row::Message(key) => vec![key.clone()],
                    Row::Tools(group) => group.iter().cloned().collect(),
                };
                keys.into_iter().map(move |key| (row, key))
            })
            .map(|(row, key)| {
                let entry = t.entry(&key).unwrap();
                (
                    row,
                    key.turn,
                    key.item,
                    serde_json::to_string(&entry.item).unwrap(),
                    entry.output.clone(),
                )
            })
            .collect()
    }
    fn command(output: Option<&str>, status: &str) -> Item {
        Item::CommandExecution {
            cwd: Some("/test".into()),
            command: "make".into(),
            status: status.into(),
            aggregated_output: output.map(str::to_owned),
            exit_code: None,
        }
    }

    #[test]
    fn a_running_command_sends_only_what_it_printed() {
        use crate::transcript::DeltaTarget;
        let (mut store, scope) = lead_store();
        let print = |store: &mut Store, text: &str| {
            store.transcripts.get_mut("lead").unwrap().observe_delta(
                "turn".into(),
                "build".into(),
                DeltaTarget::Command,
                text.into(),
            )
        };
        store.transcripts.get_mut("lead").unwrap().observe_item(
            "turn".into(),
            "build".into(),
            command(None, "inProgress"),
            false,
            None,
        );
        let mut state = store.host_snapshot(&scope);
        let mut client = crate::store::replica::tests_support::client(&state, "lead");
        // The first line turns "no output" into output: the item itself changes.
        print(&mut store, "one\n");
        let first = project_lead(&mut store, &mut state);
        assert!(
            matches!(first.as_slice(), [Change::Revised { .. }]),
            "{first:?}"
        );
        crate::store::replica::tests_support::apply(&mut client, first);
        print(&mut store, "two\n");
        print(&mut store, "three\n");
        let changes = project_lead(&mut store, &mut state);
        assert!(
            matches!(changes.as_slice(), [Change::Append { text, target: AppendTarget::Output, .. }] if text == "two\nthree\n"),
            "{changes:?}"
        );
        crate::store::replica::tests_support::apply(&mut client, changes);
        let host = store.transcripts.get("lead").unwrap();
        assert_eq!(shown(&client), shown(host));
        assert_eq!(state.transcripts["lead"], timeline(host, None));
        // Anything but more output sends the item: here the command finishes.
        store.transcripts.get_mut("lead").unwrap().observe_item(
            "turn".into(),
            "build".into(),
            command(Some("one\ntwo\nthree\n"), "completed"),
            true,
            None,
        );
        let done = project_lead(&mut store, &mut state);
        assert!(
            matches!(done.as_slice(), [Change::Revised { .. }]),
            "{done:?}"
        );
    }

    /// Every way a thread grows or changes, projected after each step. The host's
    /// copy and a client's must equal the thread whether the projection looked at
    /// the listed items only or compared them all.
    #[test]
    fn projecting_only_the_changed_items_gives_the_same_as_comparing_them_all() {
        use crate::transcript::DeltaTarget;
        let (mut store, scope) = lead_store();
        let say = |text: &str| Item::AgentMessage {
            text: text.into(),
            is_update: false,
        };
        let mut state = store.host_snapshot(&scope);
        let mut client = crate::store::replica::tests_support::client(&state, "lead");
        let mut check = |store: &mut Store, state: &mut ScopeState, step: &str| {
            let changes = project_lead(store, state);
            crate::store::replica::tests_support::apply(&mut client, changes.clone());
            let host = store.transcripts.get("lead").unwrap();
            assert_eq!(shown(&client), shown(host), "{step}");
            assert_eq!(state.transcripts["lead"], timeline(host, None), "{step}");
            assert!(project_lead(store, state).is_empty(), "{step}");
            // What changed in the items; a new turn also changes the detail.
            changes
                .into_iter()
                .filter(|change| !matches!(change, Change::TimelineState { .. }))
                .collect::<Vec<_>>()
        };
        fn t(store: &mut Store) -> &mut Transcript {
            store.transcripts.get_mut("lead").unwrap()
        }
        t(&mut store).observe_item("a".into(), "ask".into(), say("first"), true, None);
        check(&mut store, &mut state, "the first item");
        // From here the host knows what it last compared.
        for step in 0..3 {
            t(&mut store).observe_delta(
                "a".into(),
                "reply".into(),
                DeltaTarget::Agent,
                format!("word {step} "),
            );
            let changes = check(&mut store, &mut state, "a streamed reply");
            assert_eq!(changes.len(), 1, "{changes:?}");
            assert_eq!(
                matches!(changes[0], Change::Append { .. }),
                step > 0,
                "{changes:?}"
            );
        }
        // Tools join one row; an earlier item changes while a later one is added.
        t(&mut store).observe_item(
            "a".into(),
            "tool-1".into(),
            command(None, "inProgress"),
            false,
            None,
        );
        t(&mut store).observe_item(
            "a".into(),
            "tool-2".into(),
            command(Some("x"), "completed"),
            true,
            None,
        );
        t(&mut store).observe_item("a".into(), "ask".into(), say("edited"), true, None);
        t(&mut store).observe_item(
            "a".into(),
            "tool-1".into(),
            command(Some("done"), "completed"),
            true,
            None,
        );
        let changes = check(&mut store, &mut state, "tools and an edit");
        let [
            Change::Revised { items: revised, .. },
            Change::Items { items, .. },
        ] = changes.as_slice()
        else {
            panic!("{changes:?}");
        };
        assert_eq!(
            revised.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["ask"]
        );
        assert_eq!(
            items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["tool-1", "tool-2"]
        );
        // More items than are listed, fewer than a tail: everything is compared, and
        // nothing is lost.
        for n in 0..90 {
            t(&mut store).observe_item("b".into(), format!("m{n}"), say("x"), true, None);
        }
        let changes = check(&mut store, &mut state, "many items");
        assert!(
            matches!(changes.as_slice(), [Change::Items { items, .. }] if items.len() == 90),
            "{changes:?}"
        );
        // An earlier page, then a reply: listed changes resume after it.
        t(&mut store).prepend_host_item(
            ItemKey {
                turn: "0".into(),
                item: "old".into(),
            },
            say("older"),
            None,
            0,
        );
        t(&mut store).observe_delta("b".into(), "m89".into(), DeltaTarget::Agent, " more".into());
        let changes = check(&mut store, &mut state, "an earlier page");
        assert!(
            matches!(
                changes.as_slice(),
                [Change::Earlier { .. }, Change::Append { .. }]
            ),
            "{changes:?}"
        );
        t(&mut store).observe_delta(
            "b".into(),
            "m89".into(),
            DeltaTarget::Agent,
            " again".into(),
        );
        let changes = check(&mut store, &mut state, "a reply after the page");
        assert!(
            matches!(changes.as_slice(), [Change::Append { text, .. }] if text == " again"),
            "{changes:?}"
        );
        // A state that was not the one last compared is compared in full.
        let mut other = store.host_snapshot(&scope);
        t(&mut store).observe_item("c".into(), "late".into(), say("late"), true, None);
        check(&mut store, &mut state, "the first state");
        let changes = project_lead(&mut store, &mut other);
        assert!(
            matches!(changes.last(), Some(Change::Items { items, .. }) if items.len() == 1),
            "{changes:?}"
        );
        assert_eq!(other.transcripts["lead"], state.transcripts["lead"]);
    }

    #[test]
    fn an_earlier_page_sends_only_its_items_and_a_client_shows_the_same_rows() {
        let (mut store, scope) = lead_store();
        let say = |text: &str| Item::AgentMessage {
            text: text.into(),
            is_update: false,
        };
        let t = store.transcripts.get_mut("lead").unwrap();
        t.observe_item(
            "b".into(),
            "tool-2".into(),
            command(Some("x"), "completed"),
            true,
            None,
        );
        t.observe_item("b".into(), "reply".into(), say("newest"), true, None);
        let mut state = store.host_snapshot(&scope);
        let mut client = crate::store::replica::tests_support::client(&state, "lead");
        // The page ends with a tool of the same turn as the oldest row held.
        let key = |turn: &str, item: &str| ItemKey {
            turn: turn.into(),
            item: item.into(),
        };
        let t = store.transcripts.get_mut("lead").unwrap();
        t.prepend_host_item(key("b", "tool-1"), command(Some("w"), "completed"), None, 0);
        t.prepend_host_item(key("a", "reply"), say("older"), None, 0);
        t.prepend_host_item(key("a", "tool"), command(Some("v"), "completed"), None, 0);
        let changes = project_lead(&mut store, &mut state);
        let [Change::Earlier { items, .. }] = changes.as_slice() else {
            panic!("{changes:?}");
        };
        assert_eq!(
            items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["tool", "reply", "tool-1"]
        );
        crate::store::replica::tests_support::apply(&mut client, changes);
        let host = store.transcripts.get("lead").unwrap();
        assert_eq!(shown(&client), shown(host));
        assert_eq!(client.len(), 4);
        assert_eq!(client.prepended(), 2);
        // The same rows as a client that opens the thread now.
        let fresh = crate::store::replica::tests_support::client(&state, "lead");
        assert_eq!(shown(&client), shown(&fresh));
        assert_eq!(state.transcripts["lead"], timeline(host, None));
        assert!(project_lead(&mut store, &mut state).is_empty());
    }

    #[test]
    fn an_earlier_page_of_a_moved_thread_sends_the_thread_with_the_source_history_first() {
        let (mut store, scope) = lead_store();
        let say = |text: &str| Item::AgentMessage {
            text: text.into(),
            is_update: false,
        };
        let key = |turn: &str, item: &str| ItemKey {
            turn: turn.into(),
            item: item.into(),
        };
        store.transcripts.get_mut("lead").unwrap().observe_item(
            "b".into(),
            "reply".into(),
            say("newest"),
            true,
            None,
        );
        let source = item_view(
            &key("source", "reply"),
            store
                .transcripts
                .get("lead")
                .unwrap()
                .entry(&key("b", "reply"))
                .unwrap(),
        );
        store.show_moved_history("lead", vec![source], None);
        let mut state = store.host_snapshot(&scope);
        let mut client = crate::store::replica::tests_support::client(&state, "lead");
        let order = |t: &Transcript| {
            shown(t)
                .into_iter()
                .map(|(_, turn, ..)| turn)
                .collect::<Vec<_>>()
        };
        assert_eq!(order(&client), ["source", "b"]);
        store
            .transcripts
            .get_mut("lead")
            .unwrap()
            .prepend_host_item(key("a", "reply"), say("older"), None, 0);
        let changes = project_lead(&mut store, &mut state);
        assert!(
            matches!(changes.as_slice(), [Change::Transcript { .. }]),
            "{changes:?}"
        );
        client = crate::store::replica::tests_support::client(&state, "lead");
        assert_eq!(order(&client), ["source", "a", "b"]);
        // A reply streamed after it is still found behind the source history.
        store.transcripts.get_mut("lead").unwrap().observe_delta(
            "b".into(),
            "reply".into(),
            crate::transcript::DeltaTarget::Agent,
            " more".into(),
        );
        let changes = project_lead(&mut store, &mut state);
        assert!(
            matches!(changes.as_slice(), [Change::Append { text, .. }] if text == " more"),
            "{changes:?}"
        );
        assert_eq!(
            state.transcripts["lead"],
            timeline(
                store.transcripts.get("lead").unwrap(),
                store.moved_history.get("lead")
            )
        );
    }

    #[test]
    fn a_streamed_reply_does_not_send_the_reviews_again_and_a_changed_diff_does() {
        use crate::transcript::DeltaTarget;
        let (mut store, scope) = lead_store();
        let diff = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-a\n+b\n";
        let t = store.transcripts.get_mut("lead").unwrap();
        t.reviews.turn("turn", false).diff(diff.into());
        t.observe_delta(
            "turn".into(),
            "reply".into(),
            DeltaTarget::Agent,
            "First".into(),
        );
        let mut state = store.host_snapshot(&scope);
        let sent = state.transcripts["lead"].detail["reviews"].clone();
        assert!(sent.to_string().contains("diff --git"));
        let t = store.transcripts.get_mut("lead").unwrap();
        t.observe_delta(
            "turn".into(),
            "reply".into(),
            DeltaTarget::Agent,
            " more".into(),
        );
        let changes = project_lead(&mut store, &mut state);
        assert!(
            matches!(changes.as_slice(), [Change::Append { .. }]),
            "{changes:?}"
        );
        assert_eq!(state.transcripts["lead"].detail["reviews"], sent);
        // Touching a turn without changing it sends nothing either.
        store
            .transcripts
            .get_mut("lead")
            .unwrap()
            .reviews
            .turn("turn", false);
        assert!(project_lead(&mut store, &mut state).is_empty());
        let t = store.transcripts.get_mut("lead").unwrap();
        t.reviews.turn("turn", false).diff(diff.replace("+b", "+c"));
        let changes = project_lead(&mut store, &mut state);
        let [Change::TimelineState { detail, .. }] = changes.as_slice() else {
            panic!("{changes:?}");
        };
        // Only the changed diff goes out: a patch of the one turn's aggregate.
        assert_eq!(
            *detail,
            json!({"reviews":{"turns":{"turn":{"aggregate":[{"path":"a","diff":diff.replace("+b", "+c")}]}}}})
        );
        assert_eq!(
            state.transcripts["lead"].detail,
            timeline_detail(store.transcripts.get("lead").unwrap(), None)
        );
    }

    #[test]
    fn a_catalog_refresh_keeps_a_result_until_a_different_turn_finishes() {
        let mut next = row("a", "A");
        next.detail = json!({});
        let saved = json!({"turn":"first","completed_at":12,"outcome":"completed"});
        carry_result(&mut next, &saved);
        assert_eq!(next.detail["last_result"], saved);
        next.detail["last_result"]["completed_at"] = 13.into();
        carry_result(&mut next, &saved);
        assert_eq!(next.detail["last_result"], saved);
        next.detail["last_result"] = json!({"turn":"second","completed_at":14,"outcome":"failed"});
        carry_result(&mut next, &saved);
        assert_eq!(next.last_result().unwrap().turn, "second");
    }

    #[test]
    fn a_new_page_sends_only_its_rows_and_anything_else_sends_the_list() {
        let first = vec![row("a", "A"), row("b", "B")];
        let paged = vec![row("a", "A"), row("b", "B"), row("c", "C"), row("d", "D")];
        let ids = |changes: Vec<Change>| -> Vec<String> {
            changes
                .into_iter()
                .map(|c| match c {
                    Change::Session { session } => session.id,
                    Change::Sessions { sessions } => format!("all:{}", sessions.len()),
                    _ => "other".into(),
                })
                .collect()
        };
        assert_eq!(ids(session_changes(&first, &paged)), ["c", "d"]);
        let renamed = vec![row("a", "A"), row("b", "B2"), row("c", "C")];
        assert_eq!(ids(session_changes(&first, &renamed)), ["b", "c"]);
        let reordered = vec![row("b", "B"), row("a", "A")];
        assert_eq!(ids(session_changes(&first, &reordered)), ["all:2"]);
        let removed = vec![row("a", "A")];
        assert_eq!(ids(session_changes(&first, &removed)), ["all:1"]);
        assert_eq!(ids(session_changes(&[], &first)), ["all:2"]);
    }

    #[test]
    fn a_completed_turn_is_finished_even_when_a_stale_error_is_still_set() {
        use crate::{codex::frame::Frame, links::codex, runtime::Route, store::Profile};
        let scope = Scope {
            project: "/test".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let link =
            codex::Link::from_command(std::process::Command::new("/bin/cat"), |_| {}).unwrap();
        let mut store = Store::open(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: "openai".into(),
            },
            link,
        )
        .unwrap();
        let t = store.transcripts.entry("thread".into()).or_default();
        t.verified = true;
        t.ready = true;
        let mut state = store.host_snapshot(&scope);
        let mut notices = |events: Vec<Value>| -> (Vec<NotificationKind>, bool) {
            for event in events {
                let frame = Frame::decode(&serde_json::to_vec(&event).unwrap(), |_| None).unwrap();
                store.apply(codex::LinkEvent::Frame(frame));
            }
            let events = store
                .host_project(&scope, &store.changed, &mut state)
                .into_iter()
                .filter_map(|change| match change {
                    Change::Notification { event, .. } => Some(event),
                    _ => None,
                })
                .collect::<Vec<_>>();
            let errored = store
                .transcript("thread")
                .is_some_and(|t| t.error.is_some());
            (events, errored)
        };
        let complete = |turn: &str, status: &str| json!({"method":"turn/completed","params":{"threadId":"thread","turn":{"id":turn,"status":status}}});
        use NotificationKind::{Failed, Finished};
        let (events, errored) = notices(vec![complete("broken", "failed")]);
        assert_eq!(events, [Failed]);
        assert!(errored);
        // The failed turn leaves its error banner in place. The next turn
        // completed, which the recorded result reports as a success.
        let (events, errored) = notices(vec![complete("recovered", "completed")]);
        assert_eq!(events, [Finished]);
        assert!(errored);
        // A turn the user stopped is not a failure either, with the same stale
        // error still set.
        let (events, errored) = notices(vec![complete("stopped", "interrupted")]);
        assert_eq!(events, [Finished]);
        assert!(errored);
    }

    #[test]
    fn a_subagent_child_that_fails_raises_no_failure_alert() {
        use crate::{links::codex, runtime::Route, store::Profile};
        let scope = Scope {
            project: "/test".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let link =
            codex::Link::from_command(std::process::Command::new("/bin/cat"), |_| {}).unwrap();
        let mut store = Store::open(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: "openai".into(),
            },
            link,
        )
        .unwrap();
        for (id, parent) in [("parent", None), ("child", Some("parent"))] {
            store.catalog.insert(
                serde_json::from_value(json!({
                    "id":id,"cwd":scope.project,"modelProvider":"openai","name":id,
                    "parentThreadId":parent,
                }))
                .unwrap(),
            );
            store.transcripts.entry(id.into()).or_default();
        }
        // Take the initial state before the turns finish, so the projection has
        // an unfinished previous value to compare against.
        let mut state = store.host_snapshot(&scope);
        for id in ["parent", "child"] {
            let transcript = store.transcripts.get_mut(id).unwrap();
            transcript.record_result("turn", true, false);
            transcript.last_finished = Some("turn".into());
            transcript.error = Some("the turn failed".into());
        }
        let mut changed = Changed::default();
        changed.transcript("parent");
        changed.transcript("child");
        let changes = store.host_project(&scope, &changed, &mut state);
        let notified: Vec<_> = changes
            .iter()
            .filter_map(|change| match change {
                Change::Notification { thread, event, .. } => Some((thread.as_str(), *event)),
                _ => None,
            })
            .collect();
        assert_eq!(notified, [("parent", NotificationKind::Failed)]);
    }

    #[test]
    fn a_turn_that_finishes_before_its_thread_is_first_projected_still_alerts() {
        use crate::{links::codex, runtime::Route, store::Profile};
        let scope = Scope {
            project: "/test".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let link =
            codex::Link::from_command(std::process::Command::new("/bin/cat"), |_| {}).unwrap();
        let mut store = Store::open(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: "openai".into(),
            },
            link,
        )
        .unwrap();
        let mut state = store.host_snapshot(&scope);
        for id in ["live", "history"] {
            store.catalog.insert(
                serde_json::from_value(json!({
                    "id":id,"cwd":scope.project,"modelProvider":"openai","name":id,
                }))
                .unwrap(),
            );
            let t = store.transcripts.entry(id.into()).or_default();
            t.last_finished = Some("turn".into());
        }
        // A result restored from history (as OpenCode does) never alerts.
        let restored = store.transcripts.get_mut("history").unwrap();
        restored.record_result("turn", false, false);
        restored.live_result = None;
        // Only the thread whose completion this host watched alerts.
        store
            .transcripts
            .get_mut("live")
            .unwrap()
            .record_result("turn", false, false);
        let mut changed = Changed::default();
        changed.transcript("live");
        changed.transcript("history");
        let notified: Vec<_> = store
            .host_project(&scope, &changed, &mut state)
            .iter()
            .filter_map(|change| match change {
                Change::Notification { thread, event, .. } => Some((thread.clone(), *event)),
                _ => None,
            })
            .collect();
        assert_eq!(notified, [("live".to_owned(), NotificationKind::Finished)]);
    }

    #[test]
    fn only_a_confirmed_goal_on_the_matching_successful_turn_changes_the_alert() {
        use crate::{codex::frame::Frame, links::codex, runtime::Route, store::Profile};
        let scope = Scope {
            project: "/test".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let link =
            codex::Link::from_command(std::process::Command::new("/bin/cat"), |_| {}).unwrap();
        let mut store = Store::open(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: "openai".into(),
            },
            link,
        )
        .unwrap();
        let t = store.transcripts.entry("thread".into()).or_default();
        t.verified = true;
        t.ready = true;
        let mut state = store.host_snapshot(&scope);
        let mut notices = |events: Vec<Value>| {
            for event in events {
                let frame = Frame::decode(&serde_json::to_vec(&event).unwrap(), |_| None).unwrap();
                store.apply(codex::LinkEvent::Frame(frame));
            }
            store
                .host_project(&scope, &store.changed, &mut state)
                .into_iter()
                .filter_map(|change| match change {
                    Change::Notification {
                        event,
                        goal_reached,
                        ..
                    } => Some((event, goal_reached)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let update = |turn: Option<&str>, status: &str| json!({"method":"thread/goal/updated","params":{"threadId":"thread","turnId":turn,"goal":{"status":status}}});
        let clear = || json!({"method":"thread/goal/cleared","params":{"threadId":"thread"}});
        let complete = |turn: &str, status: &str| json!({"method":"turn/completed","params":{"threadId":"thread","turn":{"id":turn,"status":status}}});
        use NotificationKind::{Failed, Finished};
        assert_eq!(
            notices(vec![
                update(None, "complete"),
                complete("resume", "completed")
            ]),
            [(Finished, false)]
        );
        assert!(notices(vec![clear(), update(Some("goal"), "complete")]).is_empty());
        assert_eq!(
            notices(vec![
                update(Some("goal"), "complete"),
                complete("goal", "completed")
            ]),
            [(Finished, true)]
        );
        assert!(notices(vec![complete("goal", "completed")]).is_empty());
        assert_eq!(
            notices(vec![
                update(Some("later"), "complete"),
                complete("later", "completed")
            ]),
            [(Finished, false)],
        );
        assert_eq!(
            notices(vec![
                clear(),
                update(Some("another"), "complete"),
                complete("unrelated", "completed")
            ]),
            [(Finished, false)],
        );
        assert_eq!(
            notices(vec![
                clear(),
                update(Some("stop"), "complete"),
                complete("stop", "interrupted")
            ]),
            [(Finished, false)],
        );
        assert_eq!(
            notices(vec![
                update(None, "active"),
                update(Some("failed"), "complete"),
                complete("failed", "failed")
            ]),
            [(Failed, false)],
        );
    }

    #[test]
    fn host_projection_carries_only_a_validated_lock_screen_pair() {
        use crate::{
            asks::{Ask, Decision, LockScreenDecisions},
            links::codex,
            runtime::{RequestId, Route},
            store::Profile,
        };
        let scope = Scope {
            project: "/test".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let link =
            codex::Link::from_command(std::process::Command::new("/bin/cat"), |_| {}).unwrap();
        let mut store = Store::open(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: "openai".into(),
            },
            link,
        )
        .unwrap();
        let pair = LockScreenDecisions {
            allow_once: 0,
            deny: 1,
        };
        store.asks.push(Ask {
            reply_as_message: false,
            elicit_fields: Vec::new(),
            command: None,
            id: RequestId::Number(1),
            thread: Some("thread".into()),
            turn: None,
            item: None,
            title: "Run command".into(),
            detail: String::new(),
            questions: vec![],
            decisions: vec![
                Decision::new("Allow once", json!({})),
                Decision::new("Deny", json!({})),
            ],
            lock_screen: Some(pair),
            secret: None,
        });
        assert_eq!(store.host_snapshot(&scope).asks[0].lock_screen, Some(pair));

        store.asks[0]
            .decisions
            .push(Decision::new("Cancel turn", json!({})));
        assert_eq!(
            store.host_snapshot(&scope).asks[0].lock_screen,
            None,
            "a third decision is never projected with a two-decision pair"
        );
        store.asks[0].decisions.pop();
        store.asks[0].lock_screen = Some(LockScreenDecisions {
            allow_once: 2,
            deny: 1,
        });
        assert_eq!(
            store.host_snapshot(&scope).asks[0].lock_screen,
            None,
            "an out-of-bounds pair is never projected"
        );
    }

    #[test]
    fn a_new_approval_notice_names_its_request_only_with_a_proven_pair() {
        use crate::{
            asks::{Ask, Decision, LockScreenDecisions},
            changed::Changed,
            links::codex,
            runtime::{RequestId, Route},
            store::Profile,
        };
        let scope = Scope {
            project: "/test".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let link =
            codex::Link::from_command(std::process::Command::new("/bin/cat"), |_| {}).unwrap();
        let mut store = Store::open(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: "openai".into(),
            },
            link,
        )
        .unwrap();
        let pair = LockScreenDecisions {
            allow_once: 0,
            deny: 1,
        };
        let approvals = |store: &mut Store, lock_screen: Option<LockScreenDecisions>| {
            store.asks.clear();
            let mut state = store.host_snapshot(&scope);
            store.asks.push(Ask {
                reply_as_message: false,
                elicit_fields: Vec::new(),
                command: None,
                id: RequestId::Number(7),
                thread: Some("thread".into()),
                turn: None,
                item: None,
                title: "Run command".into(),
                detail: String::new(),
                questions: vec![],
                decisions: vec![
                    Decision::new("Allow once", json!({})),
                    Decision::new("Deny", json!({})),
                ],
                lock_screen,
                secret: None,
            });
            store.changed.mark(Changed::ASK);
            store
                .host_project(&scope, &store.changed, &mut state)
                .into_iter()
                .filter_map(|change| match change {
                    Change::Notification {
                        event: NotificationKind::Approval,
                        approval,
                        ..
                    } => Some(approval),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            approvals(&mut store, Some(pair)),
            [Some(ApprovalRef {
                id: RequestId::Number(7),
                decisions: pair,
                // The projection knows no tokens; the host fills the reference.
                reference: String::new(),
            })]
        );
        assert_eq!(
            approvals(&mut store, None),
            [None],
            "an approval without a proven pair alerts without a reference"
        );
    }

    #[test]
    fn detail_line_is_one_bounded_line() {
        assert_eq!(detail_line(" run\tcargo\n  test\u{7} "), "run cargo test");
        assert_eq!(detail_line(&"é".repeat(300)).chars().count(), DETAIL_CHARS);
        let long = detail_line(&"word ".repeat(100));
        assert_eq!(long.chars().count(), DETAIL_CHARS);
        assert!(long.ends_with('…') && !long.contains('\n'));
        assert_eq!(detail_line(&"x".repeat(DETAIL_CHARS)).len(), DETAIL_CHARS);
    }

    #[test]
    fn approval_and_question_details_name_what_is_asked() {
        let mut ask = AskView {
            changes: Vec::new(),
            command: Some(crate::asks::CommandApproval {
                command: "cargo test --locked".into(),
                cwd: None,
                decline: 1,
                allow_once: None,
                codex_execution: None,
            }),
            id: crate::runtime::RequestId::Number(1),
            token: String::new(),
            thread: Some("thread".into()),
            turn: None,
            item: None,
            choice_details: vec![],
            title: "Run command".into(),
            detail: "ignored when a command is set".into(),
            choices: vec![],
            questions: vec![],
            lock_screen: None,
            held_for_parent: false,
            secret: None,
        };
        assert_eq!(approval_detail(&ask), "Run command: cargo test --locked");
        ask.command = None;
        ask.detail = "\n  Write to src/lib.rs\nsecond line".into();
        assert_eq!(approval_detail(&ask), "Run command: Write to src/lib.rs");
        ask.detail.clear();
        assert_eq!(approval_detail(&ask), "Run command");
        ask.questions = vec![crate::asks::Question {
            id: "q".into(),
            question: "Which branch?".into(),
            header: "Branch".into(),
            is_other: false,
            is_secret: false,
            multi_select: false,
            options: None,
        }];
        assert_eq!(question_detail(&ask), "Which branch?");
    }

    #[test]
    fn a_finished_alert_quotes_the_last_message_of_its_turn() {
        use crate::{codex::frame::Frame, links::codex, runtime::Route, store::Profile};
        let scope = Scope {
            project: "/test".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let link =
            codex::Link::from_command(std::process::Command::new("/bin/cat"), |_| {}).unwrap();
        let mut store = Store::open(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: "openai".into(),
            },
            link,
        )
        .unwrap();
        let t = store.transcripts.entry("thread".into()).or_default();
        t.verified = true;
        t.ready = true;
        let mut state = store.host_snapshot(&scope);
        for event in [
            json!({"method":"item/completed","params":{"threadId":"thread","turnId":"turn","item":{"id":"first","type":"agentMessage","text":"Starting"}}}),
            json!({"method":"item/completed","params":{"threadId":"thread","turnId":"turn","item":{"id":"last","type":"agentMessage","text":"All tests\npass."}}}),
            json!({"method":"turn/completed","params":{"threadId":"thread","turn":{"id":"turn","status":"completed"}}}),
        ] {
            let frame = Frame::decode(&serde_json::to_vec(&event).unwrap(), |_| None).unwrap();
            store.apply(codex::LinkEvent::Frame(frame));
        }
        let details = store
            .host_project(&scope, &store.changed, &mut state)
            .into_iter()
            .filter_map(|change| match change {
                Change::Notification { detail, .. } => Some(detail),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(details, ["All tests pass."]);
    }

    #[test]
    fn streaming_delta_with_recovered_rows_or_unpublished_move_writer_does_not_broadcast_sessions()
    {
        use crate::transcript::DeltaTarget;
        let (mut store, scope) = lead_store();
        store.transcripts.get_mut("lead").unwrap().observe_delta(
            "turn".into(),
            "reply".into(),
            DeltaTarget::Agent,
            "Hello".into(),
        );
        // Add a second catalog row marked as an unpublished move writer.
        store.catalog.insert(
            serde_json::from_value(json!({
                "id":"staged","cwd":scope.project,"modelProvider":"openai","name":"Staged",
            }))
            .unwrap(),
        );
        store.recover_prepared_move_writer("op-1".into(), "staged");

        let mut state = store.host_snapshot(&scope);
        // Simulate engine.rs restoring an extra recovered row not present in store.threads().
        state.sessions.push(row("recovered-only", "Recovered"));
        assert_eq!(state.sessions.len(), 2);

        store.transcripts.get_mut("lead").unwrap().observe_delta(
            "turn".into(),
            "reply".into(),
            DeltaTarget::Agent,
            " world".into(),
        );
        let mut streaming = Changed::default();
        streaming.transcript_content("lead");
        let changes = store
            .host_project_rows(&streaming, &mut state, |_| {
                Ok::<_, std::convert::Infallible>(())
            })
            .unwrap();
        assert!(
            matches!(changes.as_slice(), [Change::Append { text, target: AppendTarget::Reply, .. }] if text == " world"),
            "expected only Append, got {changes:?}"
        );
        assert!(
            state.sessions.iter().any(|s| s.id == "recovered-only"),
            "recovered row must stay intact when catalog did not change"
        );
        assert!(
            !state.sessions.iter().any(|s| s.id == "staged"),
            "unpublished move writer stays hidden"
        );

        // Publishing the move writer bumps unpublished_stamp and emits the session.
        assert!(store.enable_prepared_move_writer("op-1", "staged"));
        let published = store
            .host_project_rows(&Changed::default(), &mut state, |_| {
                Ok::<_, std::convert::Infallible>(())
            })
            .unwrap();
        assert!(
            published
                .iter()
                .any(|c| matches!(c, Change::Sessions { .. } | Change::Session { .. })),
            "expected catalog update after publishing move writer, got {published:?}"
        );
        assert!(state.sessions.iter().any(|s| s.id == "staged"));
    }

    #[test]
    fn usage_and_active_updates_omit_unchanged_reviews_and_preserve_replica_summaries() {
        use crate::usage::{TokenCounts, TokenUsage};
        let (mut store, scope) = lead_store();
        let diff = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-a\n+b\n";
        let t = store.transcripts.get_mut("lead").unwrap();
        t.reviews.turn("turn", false).diff(diff.into());
        let mut state = store.host_snapshot(&scope);
        let mut client = crate::store::replica::tests_support::client(&state, "lead");
        let before_summary = client
            .reviews
            .get("turn")
            .and_then(|r| r.change_summary())
            .expect("initial summary");
        client.take_remeasure();

        // Usage tick: reviews did not change -> TimelineState omits "reviews".
        let counts = TokenCounts {
            total_tokens: 42,
            input_tokens: 20,
            output_tokens: 22,
            cached_input_tokens: 0,
            reasoning_output_tokens: 0,
        };
        store.transcripts.get_mut("lead").unwrap().usage = Some(TokenUsage {
            total: counts.clone(),
            last: counts,
            model_context_window: Some(128_000),
        });
        let changes = project_lead(&mut store, &mut state);
        let [Change::TimelineState { detail, .. }] = changes.as_slice() else {
            panic!("expected TimelineState, got {changes:?}");
        };
        assert!(
            detail.as_object().unwrap().get("reviews").is_none(),
            "unchanged reviews must be omitted on the wire: {detail}"
        );
        assert!(
            state.transcripts["lead"].detail["reviews"]
                .to_string()
                .contains("diff --git"),
            "host snapshot detail keeps full reviews"
        );
        // Applying the compact TimelineState to a replica preserves reviews & summary.
        crate::store::replica::tests_support::apply(&mut client, changes);
        assert_eq!(
            client.reviews.get("turn").and_then(|r| r.change_summary()),
            Some(before_summary)
        );
        assert!(client.take_remeasure().is_empty());

        // A real review change DOES include "reviews" and updates the replica.
        let updated_diff = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1,2 @@\n-a\n+c\n+d\n";
        store
            .transcripts
            .get_mut("lead")
            .unwrap()
            .reviews
            .turn("turn", false)
            .diff(updated_diff.into());
        let changes = project_lead(&mut store, &mut state);
        let [Change::TimelineState { detail, .. }] = changes.as_slice() else {
            panic!("expected TimelineState with updated reviews, got {changes:?}");
        };
        assert!(detail["reviews"].to_string().contains("+c"));
        crate::store::replica::tests_support::apply(&mut client, changes);
        let after_summary = client
            .reviews
            .get("turn")
            .and_then(|r| r.change_summary())
            .expect("updated summary");
        assert_eq!(after_summary.added, 2);
    }

    #[test]
    fn incremental_appends_cover_thinking_plan_and_file_change() {
        use crate::transcript::DeltaTarget;
        let (mut store, scope) = lead_store();
        let mut state = store.host_snapshot(&scope);
        let mut client = crate::store::replica::tests_support::client(&state, "lead");

        // 1. AgentMessage O(chunk) suffix append across multiple deltas.
        for chunk in ["Alpha", " beta", " gamma"] {
            store.transcripts.get_mut("lead").unwrap().observe_delta(
                "t1".into(),
                "msg".into(),
                DeltaTarget::Agent,
                chunk.into(),
            );
            let changes = project_lead(&mut store, &mut state);
            if chunk != "Alpha" {
                assert!(
                    matches!(changes.as_slice(), [Change::Append { text, target: AppendTarget::Reply, .. }] if text == chunk),
                    "{changes:?}"
                );
            }
            crate::store::replica::tests_support::apply(&mut client, changes);
        }

        // 2. Reasoning (Thinking) deltas within part 0, new part 1, then within part 1.
        let t = store.transcripts.get_mut("lead").unwrap();
        t.observe_delta(
            "t1".into(),
            "think".into(),
            DeltaTarget::Summary(0),
            "Step 1".into(),
        );
        let first = project_lead(&mut store, &mut state);
        crate::store::replica::tests_support::apply(&mut client, first);

        store.transcripts.get_mut("lead").unwrap().observe_delta(
            "t1".into(),
            "think".into(),
            DeltaTarget::Summary(0),
            " done".into(),
        );
        let think_append = project_lead(&mut store, &mut state);
        assert!(
            matches!(think_append.as_slice(), [Change::Append { text, target: AppendTarget::Thinking, .. }] if text == " done"),
            "{think_append:?}"
        );
        crate::store::replica::tests_support::apply(&mut client, think_append);

        // New summary part sends Change::Items once, then appends to part 1 incrementally.
        store.transcripts.get_mut("lead").unwrap().observe_delta(
            "t1".into(),
            "think".into(),
            DeltaTarget::Summary(1),
            "Step 2".into(),
        );
        let new_part = project_lead(&mut store, &mut state);
        assert!(
            matches!(new_part.as_slice(), [Change::Revised { .. }]),
            "{new_part:?}"
        );
        crate::store::replica::tests_support::apply(&mut client, new_part);

        store.transcripts.get_mut("lead").unwrap().observe_delta(
            "t1".into(),
            "think".into(),
            DeltaTarget::Summary(1),
            " refined".into(),
        );
        let part1_append = project_lead(&mut store, &mut state);
        assert!(
            matches!(part1_append.as_slice(), [Change::Append { text, target: AppendTarget::Thinking, .. }] if text == " refined"),
            "{part1_append:?}"
        );
        crate::store::replica::tests_support::apply(&mut client, part1_append);

        // 3. Plan deltas emit AppendTarget::Plan and do NOT double plan_text on replica.
        store.transcripts.get_mut("lead").unwrap().observe_delta(
            "t1".into(),
            "plan".into(),
            DeltaTarget::Plan,
            "1. Inspect".into(),
        );
        let first_plan = project_lead(&mut store, &mut state);
        crate::store::replica::tests_support::apply(&mut client, first_plan);

        store.transcripts.get_mut("lead").unwrap().observe_delta(
            "t1".into(),
            "plan".into(),
            DeltaTarget::Plan,
            "\n2. Fix".into(),
        );
        let plan_changes = project_lead(&mut store, &mut state);
        assert!(
            matches!(
                plan_changes.as_slice(),
                [Change::Append { text, target: AppendTarget::Plan, .. }] if text == "\n2. Fix"
            ),
            "subsequent plan deltas should emit only AppendTarget::Plan with no redundant TimelineState: {plan_changes:?}"
        );
        crate::store::replica::tests_support::apply(&mut client, plan_changes);
        assert_eq!(
            client.reviews.get("t1").unwrap().plan_text,
            "1. Inspect\n2. Fix"
        );

        // 4. FileChange output deltas emit AppendTarget::File and keep label "File changes".
        store.transcripts.get_mut("lead").unwrap().observe_delta(
            "t1".into(),
            "patch".into(),
            DeltaTarget::File,
            "@@ -1 +1 @@\n".into(),
        );
        let first_file = project_lead(&mut store, &mut state);
        crate::store::replica::tests_support::apply(&mut client, first_file);

        store.transcripts.get_mut("lead").unwrap().observe_delta(
            "t1".into(),
            "patch".into(),
            DeltaTarget::File,
            "-old\n+new\n".into(),
        );
        let file_changes = project_lead(&mut store, &mut state);
        assert!(
            matches!(file_changes.as_slice(), [Change::Append { text, target: AppendTarget::File, .. }] if text == "-old\n+new\n"),
            "{file_changes:?}"
        );
        crate::store::replica::tests_support::apply(&mut client, file_changes);

        let host = store.transcripts.get("lead").unwrap();
        assert_eq!(shown(&client), shown(host));
        assert_eq!(state.transcripts["lead"], timeline(host, None));
    }

    #[test]
    fn pure_streaming_delta_skips_session_view_rebuild_while_metadata_changes_emit_session() {
        use crate::codex::frame::Frame;
        let (mut store, scope) = lead_store();
        store.catalog.get_mut("lead").unwrap().unread = true;
        let t = store.transcripts.get_mut("lead").unwrap();
        t.set_active_turn(Some("turn-1".into()));
        t.unread = true;
        t.observe_delta(
            "turn-1".into(),
            "reply".into(),
            crate::transcript::DeltaTarget::Agent,
            "Hello".into(),
        );
        let mut state = store.host_snapshot(&scope);

        // Apply a real Codex streaming delta frame: marks transcript_content only.
        let delta_frame = Frame::decode(
            &serde_json::to_vec(&json!({
                "method": "item/agentMessage/delta",
                "params": {"threadId": "lead", "turnId": "turn-1", "itemId": "reply", "delta": " world"}
            }))
            .unwrap(),
            |_| None,
        )
        .unwrap();
        store.changed = Changed::default();
        store.apply(crate::links::codex::LinkEvent::Frame(delta_frame));

        let mut decorate_calls = 0usize;
        let changes = store
            .host_project_rows(&store.changed, &mut state, |_| {
                decorate_calls += 1;
                Ok::<_, std::convert::Infallible>(())
            })
            .unwrap();
        assert_eq!(
            decorate_calls, 0,
            "pure streaming delta must skip session_view and decorate"
        );
        assert!(
            matches!(changes.as_slice(), [Change::Append { text, .. }] if text == " world"),
            "{changes:?}"
        );

        // A metadata change (error banner) DOES rebuild SessionView and emit Change::Session.
        let error_frame = Frame::decode(
            &serde_json::to_vec(&json!({
                "method": "error",
                "params": {"threadId": "lead", "turnId": "turn-1", "error": {"message": "rate limited"}, "willRetry": false}
            }))
            .unwrap(),
            |_| None,
        )
        .unwrap();
        store
            .transcripts
            .get_mut("lead")
            .unwrap()
            .set_active_turn(None);
        store.changed = Changed::default();
        store.apply(crate::links::codex::LinkEvent::Frame(error_frame));
        let changes = store
            .host_project_rows(&store.changed, &mut state, |_| {
                decorate_calls += 1;
                Ok::<_, std::convert::Infallible>(())
            })
            .unwrap();
        assert!(
            decorate_calls > 0,
            "metadata change must rebuild SessionView"
        );
        assert!(
            changes
                .iter()
                .any(|c| matches!(c, Change::Session { session } if session.status == "failed")),
            "expected Change::Session with failed status, got {changes:?}"
        );
    }

    #[test]
    fn single_row_catalog_edits_project_in_o1_without_rebuilding_all_sessions() {
        use crate::codex::{activity, frame::Frame, notice::Status};
        let (mut store, scope) = lead_store();
        let project = scope.project.clone();
        for i in 0..1000 {
            store.catalog.insert(
                serde_json::from_value(json!({
                    "id": format!("thread-{i}"),
                    "cwd": project,
                    "modelProvider": "openai",
                    "preview": format!("preview {i}"),
                }))
                .unwrap(),
            );
        }
        let mut state = store.host_snapshot(&scope);
        assert_eq!(state.sessions.len(), 1001);

        // Verify O(1) single-probe lookup even for the last session in a 1001-row catalog.
        let (tail_idx, probes) =
            super::find_projected_session(&store.catalog, &state.sessions, "thread-999").unwrap();
        assert_eq!(tail_idx, 1000);
        assert_eq!(
            probes, 1,
            "projected session lookup must be O(1) (1 probe), not a linear scan"
        );

        // 1. Single-row rename notification on the tail row rebuilds only that row.
        let rename = Frame::decode(
            &serde_json::to_vec(&json!({
                "method": "thread/name/updated",
                "params": {"threadId": "thread-999", "threadName": "Renamed thread"}
            }))
            .unwrap(),
            |_| None,
        )
        .unwrap();
        store.changed = Changed::default();
        store.apply(crate::links::codex::LinkEvent::Frame(rename));
        assert!(store.changed.affects_catalog());
        assert!(store.changed.affects_view(Some("lead")));
        assert!(!store.changed.affects_all_sessions());
        let mut decorate_calls = 0usize;
        let changes = store
            .host_project_rows(&store.changed, &mut state, |_| {
                decorate_calls += 1;
                Ok::<_, std::convert::Infallible>(())
            })
            .unwrap();
        assert_eq!(
            decorate_calls, 1,
            "single-row rename must decorate only the renamed row"
        );
        assert!(
            matches!(changes.as_slice(), [Change::Session { session }] if session.id == "thread-999" && session.title == "Renamed thread"),
            "{changes:?}"
        );

        // 2. Single-row catalog_activity (turn started + unread) also stays O(1).
        store.changed = Changed::default();
        store.catalog_activity(&activity::Activity {
            thread: "thread-950".into(),
            turn: "t1".into(),
            change: activity::Change::TurnStarted,
        });
        assert!(store.changed.affects_catalog());
        assert!(store.changed.affects_view(Some("lead")));
        decorate_calls = 0;
        let changes = store
            .host_project_rows(&store.changed, &mut state, |_| {
                decorate_calls += 1;
                Ok::<_, std::convert::Infallible>(())
            })
            .unwrap();
        assert_eq!(
            decorate_calls, 1,
            "single-row catalog_activity must decorate only the affected row"
        );
        assert!(
            matches!(changes.as_slice(), [Change::Session { session }] if session.id == "thread-950" && session.status == "running"),
            "{changes:?}"
        );

        // 3. Single-row activity_status update also stays O(1).
        store.changed = Changed::default();
        store.activity_status(
            "thread-950",
            Status {
                kind: "idle".into(),
                flags: Vec::new(),
            },
        );
        decorate_calls = 0;
        let changes = store
            .host_project_rows(&store.changed, &mut state, |_| {
                decorate_calls += 1;
                Ok::<_, std::convert::Infallible>(())
            })
            .unwrap();
        assert_eq!(decorate_calls, 1);
        assert!(
            matches!(changes.as_slice(), [Change::Session { session }] if session.id == "thread-950" && session.status == "idle"),
            "{changes:?}"
        );

        // 4. Updating an existing row via record_row stays O(1); inserting a new row refreshes all.
        store.changed = Changed::default();
        let updated: ThreadRow = serde_json::from_value(json!({
            "id": "thread-998",
            "cwd": project,
            "modelProvider": "openai",
            "preview": "updated preview",
        }))
        .unwrap();
        store.record_row(updated);
        decorate_calls = 0;
        let changes = store
            .host_project_rows(&store.changed, &mut state, |_| {
                decorate_calls += 1;
                Ok::<_, std::convert::Infallible>(())
            })
            .unwrap();
        assert_eq!(decorate_calls, 1);
        assert!(
            matches!(changes.as_slice(), [Change::Session { session }] if session.id == "thread-998" && session.title == "updated preview"),
            "{changes:?}"
        );

        store.changed = Changed::default();
        let added: ThreadRow = serde_json::from_value(json!({
            "id": "thread-new",
            "cwd": project,
            "modelProvider": "openai",
            "preview": "brand new",
        }))
        .unwrap();
        store.record_row(added);
        assert!(store.changed.affects_all_sessions());
        decorate_calls = 0;
        let changes = store
            .host_project_rows(&store.changed, &mut state, |_| {
                decorate_calls += 1;
                Ok::<_, std::convert::Infallible>(())
            })
            .unwrap();
        assert_eq!(decorate_calls, 1002);
        assert!(
            changes
                .iter()
                .any(|c| matches!(c, Change::Session { session } if session.id == "thread-new")),
            "{changes:?}"
        );

        // 4. Adding and resolving an ask updates only the 1 affected thread in O(1).
        store.changed = Changed::default();
        store.asks.push(crate::asks::Ask {
            reply_as_message: false,
            elicit_fields: Vec::new(),
            command: None,
            id: crate::codex::frame::RequestId::Number(99),
            thread: Some("thread-998".into()),
            turn: None,
            item: None,
            title: "Run command".into(),
            detail: String::new(),
            questions: vec![],
            decisions: vec![crate::asks::Decision::new("Allow once", json!({}))],
            lock_screen: None,
            secret: None,
        });
        store.changed.mark(Changed::ASK);
        assert!(!store.changed.affects_all_sessions());
        assert!(store.changed.affects_catalog());
        decorate_calls = 0;
        let changes = store
            .host_project_rows(&store.changed, &mut state, |_| {
                decorate_calls += 1;
                Ok::<_, std::convert::Infallible>(())
            })
            .unwrap();
        assert_eq!(
            decorate_calls, 1,
            "adding an ask must decorate only the affected row"
        );
        assert!(
            changes.iter().any(|c| matches!(c, Change::Session { session } if session.id == "thread-998" && session.status == "needs_input")),
            "{changes:?}"
        );

        store.changed = Changed::default();
        store.asks.clear();
        store.changed.mark(Changed::ASK);
        decorate_calls = 0;
        let changes = store
            .host_project_rows(&store.changed, &mut state, |_| {
                decorate_calls += 1;
                Ok::<_, std::convert::Infallible>(())
            })
            .unwrap();
        assert_eq!(
            decorate_calls, 1,
            "clearing an ask must decorate only the affected row"
        );
        assert!(
            changes.iter().any(|c| matches!(c, Change::Session { session } if session.id == "thread-998" && session.status == "idle")),
            "{changes:?}"
        );
    }

    /// One item of every kind, as a long session holds them.
    fn every_kind(turn: &str, n: usize) -> Vec<(ItemKey, Item, Option<String>)> {
        use crate::transcript::item::{Content, FileChange};
        let key = |item: &str| ItemKey {
            turn: turn.into(),
            item: format!("{item}-{n}"),
        };
        let printed = format!("output line {n} of a build\n").repeat(60);
        vec![
            (
                key("user"),
                Item::UserMessage {
                    source: None,
                    content: vec![
                        Content {
                            text: Some(format!("Please look at {n}")),
                            path: None,
                        },
                        Content {
                            text: None,
                            path: Some("/test/a.rs".into()),
                        },
                    ],
                },
                None,
            ),
            (
                key("think"),
                Item::Reasoning {
                    summary: vec!["First".into(), "Second".into()],
                },
                None,
            ),
            // A Claude command: its output beside the item is the aggregated output.
            (
                key("claude"),
                command(Some(&printed), "completed"),
                Some(printed.clone()),
            ),
            // A Codex command: no output beside the item.
            (key("codex"), command(Some(&printed), "completed"), None),
            (
                key("running"),
                command(None, "inProgress"),
                Some("so far".into()),
            ),
            (
                key("edit"),
                Item::FileChange {
                    status: "completed".into(),
                    changes: vec![FileChange::new("a.rs", "@@ -1 +1 @@\n-a\n+b\n")],
                },
                Some("patched".into()),
            ),
            (
                key("tool"),
                Item::ToolCall {
                    status: "completed".into(),
                    tool: "Read".into(),
                },
                Some(printed.clone()),
            ),
            (
                key("search"),
                Item::WebSearch {
                    query: "rust".into(),
                },
                None,
            ),
            (
                key("unknown"),
                Item::Unknown {
                    kind: "imageView".into(),
                    status: "completed".into(),
                },
                None,
            ),
            (
                key("reply"),
                Item::AgentMessage {
                    text: format!("Done with {n}"),
                    is_update: false,
                },
                None,
            ),
            (
                key("plan"),
                Item::Plan {
                    text: "1. Look".into(),
                },
                None,
            ),
        ]
    }

    fn long_lead(turns: usize) -> (Store, Scope) {
        let (mut store, scope) = lead_store();
        let t = store.transcripts.get_mut("lead").unwrap();
        for n in 0..turns {
            for (key, item, output) in every_kind(&format!("turn-{n}"), n) {
                t.observe_item(key.turn, key.item, item, true, output);
            }
        }
        (store, scope)
    }

    #[test]
    fn a_slim_item_restores_to_the_item_the_host_built() {
        let (store, scope) = long_lead(1);
        let state = store.host_snapshot(&scope);
        for full in &state.transcripts["lead"].items {
            let mut slim = full.clone();
            slim.slim();
            match full.role.as_str() {
                "tool" | "user" | "thinking" => assert_eq!(slim.text, "", "{full:?}"),
                _ => assert_eq!(slim.text, full.text),
            }
            if full.id.starts_with("claude") {
                assert!(slim.detail.get("output").is_none(), "{slim:?}");
            }
            let mut restored = slim.clone();
            restored.restore();
            assert_eq!(&restored, full);
            // A client holds the same item whichever form it was sent.
            let (mut sent_full, mut sent_slim) = (Transcript::default(), Transcript::default());
            crate::store::replica::apply_item(&mut sent_full, full.clone()).unwrap();
            crate::store::replica::apply_item(&mut sent_slim, slim).unwrap();
            assert_eq!(shown(&sent_slim), shown(&sent_full));
        }
        // An item whose text is not what the host derives keeps it.
        let mut odd = state.transcripts["lead"].items[0].clone();
        odd.text = "shown differently".into();
        let mut slim = odd.clone();
        slim.slim();
        assert_eq!(slim, odd);
    }

    #[test]
    fn a_long_thread_goes_out_as_a_slim_tail_and_pages_back_to_the_whole_history() {
        let (mut store, scope) = long_lead(30);
        let mut state = store.host_snapshot(&scope);
        let full = &state.transcripts["lead"];
        let total = full.items.len();
        assert_eq!(total, 330);
        // The snapshot itself carries no transcript.
        let snapshot = serde_json::to_vec(&state.without_items()).unwrap();
        assert!(snapshot.len() < 4 * 1024, "{}", snapshot.len());

        let whole = serde_json::to_vec(full).unwrap().len();
        let tail = crate::host_protocol::slim::tail(full);
        assert!(!tail.items.is_empty());
        assert!(tail.items.len() < TAIL_ITEMS);
        assert_eq!(tail.hidden + tail.items.len(), total);
        // Each item's content once: the whole thread in the slim form is about
        // half the size, and the tail a third of that.
        let mut slim = full.clone();
        slim.items.iter_mut().for_each(TimelineItem::slim);
        let slim = serde_json::to_vec(&slim).unwrap().len();
        let sent = serde_json::to_vec(&tail).unwrap().len();
        assert!(slim * 100 < whole * 60, "slim {slim} of {whole}");
        assert!(sent * 100 < whole * 20, "tail {sent} of {whole}");

        // A client pages back to what a client sent the whole thread holds.
        let mut client = crate::store::replica::tests_support::client(&state, "lead");
        assert!(client.has_older());
        let mut pages = 0;
        while client.host_hidden > 0 {
            let first = client.first_key().unwrap().clone();
            let (items, hidden) = crate::host_protocol::slim::page_before(
                &state.transcripts["lead"],
                &first.turn,
                &first.item,
            )
            .unwrap();
            crate::store::replica::prepend_items(&mut client, items).unwrap();
            let older = client.host_older;
            client.set_host_older(hidden, older);
            pages += 1;
        }
        assert_eq!(pages, 3);
        assert!(!client.has_older());
        let host = store.transcripts.get("lead").unwrap();
        assert_eq!(shown(&client), shown(host));

        // A change to an item before a client's tail reaches only clients that hold it.
        store.transcripts.get_mut("lead").unwrap().observe_item(
            "turn-0".into(),
            "reply-0".into(),
            Item::AgentMessage {
                text: "Edited".into(),
                is_update: false,
            },
            true,
            None,
        );
        let changes = project_lead(&mut store, &mut state);
        assert!(
            matches!(changes.as_slice(), [Change::Revised { items, .. }] if items[0].id == "reply-0"),
            "{changes:?}"
        );
        let mut tail_client = replica_with(&state, "lead");
        let before = shown(tail_client.transcript("lead").unwrap());
        apply_remote(&mut tail_client, changes.clone());
        assert_eq!(shown(tail_client.transcript("lead").unwrap()), before);
        crate::store::replica::tests_support::apply(&mut client, changes);
        assert_eq!(
            shown(&client),
            shown(store.transcripts.get("lead").unwrap())
        );
    }

    /// `value` without null members, at any depth: what a replica that merged
    /// every patch holds.
    fn without_nulls(value: &Value) -> Value {
        match value {
            Value::Object(map) => Value::Object(
                map.iter()
                    .filter(|(_, v)| !v.is_null())
                    .map(|(k, v)| (k.clone(), without_nulls(v)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    #[test]
    fn details_go_out_as_patches_that_merge_back_to_the_whole_detail() {
        let (mut store, scope) = long_lead(2);
        let mut state = store.host_snapshot(&scope);
        let mut client = replica_with(&state, "lead");
        apply_remote(
            &mut client,
            vec![Change::State {
                connection: state.connection.clone(),
                capabilities: state.capabilities.clone(),
                detail: state.detail.clone(),
            }],
        );
        let len = |v: &Value| serde_json::to_vec(v).unwrap().len();
        let (mut whole, mut sent) = (0, 0);
        for step in 0..16 {
            let t = store.transcripts.get_mut("lead").unwrap();
            match step % 4 {
                0 => t.reviews.turn(&format!("turn-{step}"), false).diff(format!(
                    "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+{}\n",
                    "x".repeat(4000)
                )),
                1 => {
                    t.usage = Some(crate::usage::TokenUsage {
                        total: Default::default(),
                        last: crate::usage::TokenCounts {
                            total_tokens: step,
                            ..Default::default()
                        },
                        model_context_window: Some(200_000),
                    })
                }
                2 => t.error = (step % 8 == 2).then(|| "The turn failed.".into()),
                _ => t.model = Some(format!("model-{step}")),
            }
            store.notice = (step % 2 == 0).then(|| format!("Notice {step}"));
            let mut changed = Changed::default();
            changed.transcript("lead");
            changed.mark(Changed::NOTICE);
            let changes = store
                .host_project_rows(&changed, &mut state, |_| {
                    Ok::<_, std::convert::Infallible>(())
                })
                .unwrap();
            for change in &changes {
                match change {
                    Change::TimelineState { detail, .. } => {
                        sent += len(detail);
                        whole += len(&state.transcripts["lead"].detail);
                    }
                    Change::State { detail, .. } => {
                        sent += len(detail);
                        whole += len(&state.detail);
                    }
                    _ => {}
                }
            }
            apply_remote(&mut client, changes);
            let held = client.transcript("lead").unwrap();
            assert_eq!(
                timeline_detail(held, None),
                state.transcripts["lead"].detail,
                "step {step}"
            );
            assert_eq!(
                client.remote().unwrap().detail,
                without_nulls(&state.detail),
                "step {step}"
            );
        }
        // Each change sends what changed: one turn's diff, not every turn's.
        assert!(sent * 100 < whole * 15, "sent {sent} of {whole}");
    }

    #[test]
    fn a_codex_thread_read_into_an_empty_timeline_goes_out_as_its_tail() {
        let (mut store, scope) = lead_store();
        let mut state = store.host_snapshot(&scope);
        let project = |store: &mut Store, state: &mut ScopeState| {
            let mut changed = Changed::default();
            changed.transcript("fresh");
            let mut changes = store
                .host_project_rows(&changed, state, |_| Ok::<_, std::convert::Infallible>(()))
                .unwrap();
            changes
                .iter_mut()
                .for_each(crate::host_protocol::slim::wire);
            changes
        };
        // Opening the thread: Codex is asked to read it, and the thread shows loading.
        store.mark_loading("fresh");
        let opened = project(&mut store, &mut state);
        assert!(
            matches!(opened.as_slice(), [Change::Transcript { timeline, .. }] if timeline.items.is_empty()),
            "{opened:?}"
        );
        // The read's history fills it.
        let items: Vec<_> = (0..300)
            .map(|n| json!({"id":format!("reply-{n}"),"type":"agentMessage","text":format!("Reply {n}")}))
            .collect();
        let page = serde_json::from_value(
            json!({"data":[{"id":"turn","status":"completed","items":items}]}),
        )
        .unwrap();
        store.history_page("fresh", page);
        let read = project(&mut store, &mut state);
        let sent: Vec<_> = read
            .iter()
            .filter(|c| !matches!(c, Change::TimelineState { .. }))
            .collect();
        let [Change::Transcript { timeline, .. }] = sent.as_slice() else {
            panic!("expected the thread's tail, got {read:?}");
        };
        assert_eq!(timeline.items.len(), TAIL_ITEMS);
        assert_eq!(timeline.hidden, 300 - TAIL_ITEMS);
        assert_eq!(timeline.items[0].id, "reply-200");
        assert_eq!(state.transcripts["fresh"].items.len(), 300);
        // A reply after that is an item again.
        store.transcripts.get_mut("fresh").unwrap().observe_item(
            "turn".into(),
            "reply-300".into(),
            Item::AgentMessage {
                text: "More".into(),
                is_update: false,
            },
            true,
            None,
        );
        let next = project(&mut store, &mut state);
        assert!(
            next.iter()
                .any(|c| matches!(c, Change::Items { items, .. } if items.len() == 1)),
            "{next:?}"
        );
    }

    /// A replica store that asked the host for `thread` and holds its tail.
    fn replica_with(state: &ScopeState, thread: &str) -> Store {
        use crate::runtime::Route;
        let mut store = Store::remote_client(
            crate::store::Profile {
                project: "/test".into(),
                route: Route::CODEX_SUBSCRIPTION,
                provider: "openai".into(),
            },
            |_, _| Ok("sent".into()),
        );
        apply_remote(
            &mut store,
            vec![Change::Transcript {
                thread: thread.into(),
                timeline: crate::host_protocol::slim::tail(&state.transcripts[thread]),
            }],
        );
        store
    }
    fn apply_remote(store: &mut Store, mut changes: Vec<Change>) {
        changes
            .iter_mut()
            .for_each(crate::host_protocol::slim::wire);
        store
            .apply_host(Server::Delta {
                cursor: Cursor {
                    epoch: "e".into(),
                    seq: 1,
                },
                scope: Scope {
                    project: "/test".into(),
                    route: crate::runtime::Route::CODEX_SUBSCRIPTION,
                },
                changes,
            })
            .unwrap();
    }

    #[test]
    fn a_replica_ignores_changes_to_a_thread_until_the_host_sends_its_items() {
        let (mut store, scope) = long_lead(1);
        let mut state = store.host_snapshot(&scope);
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = sent.clone();
        let mut replica = Store::remote_client(
            crate::store::Profile {
                project: "/test".into(),
                route: crate::runtime::Route::CODEX_SUBSCRIPTION,
                provider: "openai".into(),
            },
            move |action, _| {
                log.lock().unwrap().push(action);
                Ok("sent".into())
            },
        );
        replica
            .apply_host(Server::Snapshot {
                cursor: Cursor {
                    epoch: "e".into(),
                    seq: 0,
                },
                scopes: vec![state.without_items()],
            })
            .unwrap();
        replica
            .dispatch(crate::actions::Action::SelectThread("lead".into()))
            .unwrap();
        assert!(matches!(
            sent.lock().unwrap().as_slice(),
            [crate::actions::Action::SelectThread(_), crate::actions::Action::ReadItems(id, None)] if id == "lead"
        ));
        // A reply streams before the items arrive: it is not a history of its own.
        store.transcripts.get_mut("lead").unwrap().observe_delta(
            "turn-0".into(),
            "late".into(),
            crate::transcript::DeltaTarget::Agent,
            "Hello".into(),
        );
        let changes = project_lead(&mut store, &mut state);
        apply_remote(&mut replica, changes);
        assert!(
            replica
                .transcript("lead")
                .is_some_and(|t| t.is_empty() && t.is_loading())
        );
        // The host's answer holds everything up to now.
        let answer = vec![Change::Transcript {
            thread: "lead".into(),
            timeline: state.transcripts["lead"].clone(),
        }];
        apply_remote(&mut replica, answer);
        assert_eq!(
            shown(replica.transcript("lead").unwrap()),
            shown(store.transcripts.get("lead").unwrap())
        );
        // A second selection does not ask again.
        replica
            .dispatch(crate::actions::Action::SelectThread("lead".into()))
            .unwrap();
        assert_eq!(sent.lock().unwrap().len(), 3);
    }

    #[test]
    fn an_approval_carries_the_diff_to_a_client_that_did_not_open_its_thread() {
        use crate::{asks::Ask, runtime::RequestId, transcript::item::FileChange};
        let (mut store, scope) = lead_store();
        store.transcripts.get_mut("lead").unwrap().observe_item(
            "turn".into(),
            "edit".into(),
            Item::FileChange {
                status: "inProgress".into(),
                changes: vec![FileChange::new("a.rs", "@@ -1 +1 @@\n-a\n+b\n")],
            },
            false,
            None,
        );
        store.asks.push(Ask {
            reply_as_message: false,
            elicit_fields: Vec::new(),
            command: None,
            id: RequestId::Number(3),
            thread: Some("lead".into()),
            turn: Some("turn".into()),
            item: Some("edit".into()),
            title: "Apply file changes".into(),
            detail: String::new(),
            questions: vec![],
            decisions: vec![],
            lock_screen: None,
            secret: None,
        });
        let state = store.host_snapshot(&scope);
        let expected = store.ask_preview(&store.asks()[0]).unwrap();
        assert!(expected.contains("+b"), "{expected}");
        // A client that never read the thread's items.
        let mut replica = Store::remote_client(
            crate::store::Profile {
                project: "/test".into(),
                route: crate::runtime::Route::CODEX_SUBSCRIPTION,
                provider: "openai".into(),
            },
            |_, _| Ok("sent".into()),
        );
        apply_remote(&mut replica, vec![Change::Asks { asks: state.asks }]);
        assert!(replica.transcript("lead").is_none());
        let ask = &replica.asks()[0];
        assert_eq!(replica.ask_preview(ask), Some(expected));
    }

    /// What a replica sent, with the ID of each request.
    type Requests = std::sync::Arc<std::sync::Mutex<Vec<(String, Action)>>>;
    /// A replica that logs what it sends, each request with its own ID, holding the
    /// tail of `thread`.
    fn logging_replica(state: &ScopeState, thread: &str) -> (Store, Requests) {
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = sent.clone();
        let mut replica = Store::remote_client(
            crate::store::Profile {
                project: "/test".into(),
                route: crate::runtime::Route::CODEX_SUBSCRIPTION,
                provider: "openai".into(),
            },
            move |action, _| {
                let mut log = log.lock().unwrap();
                let id = format!("request-{}", log.len());
                log.push((id.clone(), action));
                Ok(id)
            },
        );
        apply_remote(
            &mut replica,
            vec![Change::Transcript {
                thread: thread.into(),
                timeline: crate::host_protocol::slim::tail(&state.transcripts[thread]),
            }],
        );
        (replica, sent)
    }

    #[test]
    fn load_older_reads_each_page_from_the_host_back_to_the_whole_history() {
        let (store, scope) = long_lead(30);
        let state = store.host_snapshot(&scope);
        let (mut replica, sent) = logging_replica(&state, "lead");
        let mut pages = 0;
        while replica.transcript("lead").unwrap().has_older() {
            replica.dispatch(Action::LoadOlder("lead".into())).unwrap();
            assert!(replica.transcript("lead").unwrap().is_paging());
            // Asking again while the page is on its way sends nothing more.
            replica.dispatch(Action::LoadOlder("lead".into())).unwrap();
            let (request, Action::ReadItems(thread, Some((turn, id)))) =
                sent.lock().unwrap().last().cloned().unwrap()
            else {
                panic!("expected a page request")
            };
            assert_eq!(sent.lock().unwrap().len(), pages + 1);
            assert_eq!(thread, "lead");
            // What the host's engine answers: the page, then the acknowledgement.
            let (items, hidden) =
                crate::host_protocol::slim::page_before(&state.transcripts["lead"], &turn, &id)
                    .unwrap();
            apply_remote(
                &mut replica,
                vec![Change::Older {
                    thread,
                    items,
                    hidden,
                }],
            );
            replica.apply_host(Server::Ack { id: request }).unwrap();
            assert!(!replica.transcript("lead").unwrap().is_paging());
            pages += 1;
        }
        assert_eq!(pages, 3);
        assert_eq!(
            shown(replica.transcript("lead").unwrap()),
            shown(store.transcripts.get("lead").unwrap())
        );
    }

    #[test]
    fn a_page_request_the_host_answers_without_a_page_can_be_asked_again() {
        let (store, scope) = long_lead(30);
        let state = store.host_snapshot(&scope);
        let (mut replica, sent) = logging_replica(&state, "lead");
        for answer in ["ack", "error"] {
            replica.dispatch(Action::LoadOlder("lead".into())).unwrap();
            let (request, _) = sent.lock().unwrap().last().cloned().unwrap();
            // The host closed the route and no longer holds the items, or refused.
            let reply = match answer {
                "ack" => Server::Ack { id: request },
                _ => Server::Error {
                    id: Some(request),
                    message: "refused".into(),
                },
            };
            replica.apply_host(reply).unwrap();
            assert!(!replica.transcript("lead").unwrap().is_paging(), "{answer}");
        }
        assert_eq!(sent.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_page_request_that_could_not_be_sent_is_asked_again() {
        use crate::actions::Action;
        let (store, scope) = long_lead(30);
        let state = store.host_snapshot(&scope);
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = sent.clone();
        let full = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let queue = full.clone();
        let mut replica = Store::remote_client(
            crate::store::Profile {
                project: "/test".into(),
                route: crate::runtime::Route::CODEX_SUBSCRIPTION,
                provider: "openai".into(),
            },
            move |action, _| {
                if matches!(action, Action::ReadItems(..))
                    && queue.load(std::sync::atomic::Ordering::SeqCst)
                {
                    return Err(std::io::Error::other("The send queue is full"));
                }
                log.lock().unwrap().push(action);
                Ok("sent".into())
            },
        );
        apply_remote(
            &mut replica,
            vec![Change::Transcript {
                thread: "lead".into(),
                timeline: crate::host_protocol::slim::tail(&state.transcripts["lead"]),
            }],
        );
        assert!(replica.dispatch(Action::LoadOlder("lead".into())).is_err());
        full.store(false, std::sync::atomic::Ordering::SeqCst);
        replica.dispatch(Action::LoadOlder("lead".into())).unwrap();
        assert!(matches!(
            sent.lock().unwrap().as_slice(),
            [Action::ReadItems(id, Some(_))] if id == "lead"
        ));
    }

    #[test]
    fn a_resumed_replica_keeps_its_older_pages_and_asks_again_for_the_one_it_lost() {
        use crate::{links::LinkEvent, transcript::DeltaTarget};
        let (mut store, scope) = long_lead(30);
        let mut state = store.host_snapshot(&scope);
        let (mut previous, old_sent) = logging_replica(&state, "lead");
        previous.selected = Some("lead".into());
        // One older page arrives; the next request is on its way when the link closes.
        previous.dispatch(Action::LoadOlder("lead".into())).unwrap();
        let (request, Action::ReadItems(thread, Some((turn, id)))) =
            old_sent.lock().unwrap().last().cloned().unwrap()
        else {
            panic!("expected a page request")
        };
        let (items, hidden) =
            crate::host_protocol::slim::page_before(&state.transcripts["lead"], &turn, &id)
                .unwrap();
        apply_remote(
            &mut previous,
            vec![Change::Older {
                thread,
                items,
                hidden,
            }],
        );
        previous.apply_host(Server::Ack { id: request }).unwrap();
        previous.dispatch(Action::LoadOlder("lead".into())).unwrap();
        assert!(previous.transcript("lead").unwrap().is_paging());
        previous.apply(LinkEvent::Closed {
            reason: "gone".into(),
            stderr_tail: vec![],
        });

        // Meanwhile the host revises an item in the page this client holds and one
        // before it, and a running command prints more.
        for n in [20, 2] {
            assert_eq!(
                previous.transcript("lead").unwrap().holds(&ItemKey {
                    turn: format!("turn-{n}"),
                    item: format!("codex-{n}"),
                }),
                n == 20
            );
            store.transcripts.get_mut("lead").unwrap().observe_item(
                format!("turn-{n}"),
                format!("codex-{n}"),
                command(Some("changed\n"), "completed"),
                true,
                None,
            );
        }
        let revised = project_lead(&mut store, &mut state);
        assert!(
            matches!(revised.as_slice(), [Change::Revised { items, .. }] if items.len() == 2),
            "{revised:?}"
        );
        let print = |store: &mut Store, text: &str| {
            store.transcripts.get_mut("lead").unwrap().observe_delta(
                "turn-29".into(),
                "running-29".into(),
                DeltaTarget::Command,
                text.into(),
            )
        };
        // Its first output changes the item; what follows is appended.
        print(&mut store, "one\n");
        let printed = project_lead(&mut store, &mut state);
        assert!(
            matches!(printed.as_slice(), [Change::Revised { .. }]),
            "{printed:?}"
        );
        print(&mut store, "two\n");
        let appended = project_lead(&mut store, &mut state);
        assert!(
            matches!(appended.as_slice(), [Change::Append { .. }]),
            "{appended:?}"
        );

        // A new connection resumes at the cursor the closed one applied.
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = sent.clone();
        let mut replica = Store::remote_client(
            crate::store::Profile {
                project: "/test".into(),
                route: crate::runtime::Route::CODEX_SUBSCRIPTION,
                provider: "openai".into(),
            },
            move |action, _| {
                let mut log = log.lock().unwrap();
                let id = format!("resumed-{}", log.len());
                log.push((id.clone(), action));
                Ok(id)
            },
        );
        replica.set_resume(
            Some(Cursor {
                epoch: "e".into(),
                seq: 1,
            }),
            Box::new(|| Ok(())),
        );
        replica.recover_from(&mut previous);
        let t = replica.transcript("lead").unwrap();
        assert!(!t.is_paging(), "the lost page request can be made again");
        assert!(t.has_older());
        // It holds the thread's items: it does not ask for its tail again.
        assert!(
            !sent
                .lock()
                .unwrap()
                .iter()
                .any(|(_, action)| matches!(action, Action::ReadItems(_, None))),
            "{:?}",
            sent.lock().unwrap()
        );
        apply_remote(&mut replica, revised);
        apply_remote(&mut replica, printed);
        apply_remote(&mut replica, appended);
        // Paging back reads the rest, the revised hidden item as the host holds it now.
        let mut pages = 0;
        while replica.transcript("lead").unwrap().has_older() {
            let before = sent.lock().unwrap().len();
            replica.dispatch(Action::LoadOlder("lead".into())).unwrap();
            let (request, Action::ReadItems(thread, Some((turn, id)))) =
                sent.lock().unwrap().last().cloned().unwrap()
            else {
                panic!("expected a page request")
            };
            assert_eq!(sent.lock().unwrap().len(), before + 1);
            let (items, hidden) =
                crate::host_protocol::slim::page_before(&state.transcripts["lead"], &turn, &id)
                    .unwrap();
            apply_remote(
                &mut replica,
                vec![Change::Older {
                    thread,
                    items,
                    hidden,
                }],
            );
            replica.apply_host(Server::Ack { id: request }).unwrap();
            pages += 1;
        }
        assert_eq!(pages, 2);
        assert_eq!(
            shown(replica.transcript("lead").unwrap()),
            shown(store.transcripts.get("lead").unwrap())
        );
    }

    #[test]
    fn a_thread_the_client_never_opened_keeps_its_running_error_and_unread_state() {
        let (store, scope) = long_lead(1);
        let mut state = store.host_snapshot(&scope);
        let lead = state.transcripts.get_mut("lead").unwrap();
        lead.detail["active"] = json!("turn-1");
        lead.detail["unread"] = json!(true);
        let snapshot = state.without_items();
        assert!(snapshot.transcripts["lead"].items.is_empty());
        assert!(snapshot.transcripts["lead"].detail.get("reviews").is_none());
        assert_eq!(
            snapshot.transcripts["lead"].hidden,
            state.transcripts["lead"].items.len()
        );
        let (mut replica, sent) = {
            let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let log = sent.clone();
            let replica = Store::remote_client(
                crate::store::Profile {
                    project: "/test".into(),
                    route: crate::runtime::Route::CODEX_SUBSCRIPTION,
                    provider: "openai".into(),
                },
                move |action, _| {
                    log.lock().unwrap().push(action);
                    Ok("sent".into())
                },
            );
            (replica, sent)
        };
        replica
            .apply_host(Server::Snapshot {
                cursor: Cursor {
                    epoch: "e".into(),
                    seq: 0,
                },
                scopes: vec![snapshot],
            })
            .unwrap();
        let t = replica.transcript("lead").unwrap();
        assert_eq!(t.active_turn(), Some("turn-1"));
        assert!(t.unread() && t.is_empty());
        // The host holds it ready, but this replica has none of its items yet.
        assert_eq!(state.transcripts["lead"].detail["ready"], true);
        assert!(!t.is_ready());
        // Its state changes while its items stay on the host.
        let mut detail = state.transcripts["lead"].detail.clone();
        detail["active"] = Value::Null;
        detail["error"] = json!("boom");
        apply_remote(
            &mut replica,
            vec![Change::TimelineState {
                thread: "lead".into(),
                detail,
            }],
        );
        let t = replica.transcript("lead").unwrap();
        assert_eq!((t.active_turn(), t.error()), (None, Some("boom")));
        assert!(!t.is_ready());
        assert!(sent.lock().unwrap().is_empty(), "nothing was read");
        // Opening it reads its items and shows it loading until they come.
        replica
            .dispatch(Action::SelectThread("lead".into()))
            .unwrap();
        assert!(replica.transcript("lead").unwrap().is_loading());
        assert!(matches!(
            sent.lock().unwrap().as_slice(),
            [Action::SelectThread(_), Action::ReadItems(id, None)] if id == "lead"
        ));
        // Its state alone, while the items are on their way, does not make it ready.
        apply_remote(
            &mut replica,
            vec![Change::TimelineState {
                thread: "lead".into(),
                detail: state.transcripts["lead"].detail.clone(),
            }],
        );
        let t = replica.transcript("lead").unwrap();
        assert!(!t.is_ready() && t.is_loading());
        // Its items do.
        apply_remote(
            &mut replica,
            vec![Change::Transcript {
                thread: "lead".into(),
                timeline: state.transcripts["lead"].clone(),
            }],
        );
        let t = replica.transcript("lead").unwrap();
        assert!(t.is_ready() && !t.is_loading() && !t.is_empty());
    }

    #[test]
    fn bulk_history_read_populates_fresh_timeline_detail_in_transcript() {
        let (mut store, scope) = lead_store();
        let t = store.transcripts.get_mut("lead").unwrap();
        t.ready = false;
        t.loading = true;
        let mut state = store.host_snapshot(&scope);
        assert_eq!(state.transcripts["lead"].detail["loading"], true);
        assert_eq!(state.transcripts["lead"].detail["ready"], false);

        let mut replica = Store::remote_client(
            crate::store::Profile {
                project: "/test".into(),
                route: crate::runtime::Route::CODEX_SUBSCRIPTION,
                provider: "openai".into(),
            },
            |_, _| Ok("sent".into()),
        );
        replica
            .apply_host(Server::Snapshot {
                cursor: Cursor {
                    epoch: "e".into(),
                    seq: 0,
                },
                scopes: vec![state.clone()],
            })
            .unwrap();
        assert!(replica.transcript("lead").unwrap().is_loading());

        let loaded = store.transcripts.get_mut("lead").unwrap();
        let bulk_turns = TAIL_ITEMS + 20;
        for i in 0..bulk_turns {
            loaded.observe_item(
                format!("turn-{i}"),
                format!("msg-{i}"),
                Item::AgentMessage {
                    text: format!("message {i}"),
                    is_update: false,
                },
                true,
                None,
            );
        }
        loaded.observe_item(
            "turn-0".into(),
            "plan-0".into(),
            Item::Plan {
                text: "Ship the fix".into(),
            },
            true,
            None,
        );
        loaded.loading = false;
        loaded.ready = true;

        let delta = project_lead(&mut store, &mut state);
        let bulk = delta
            .iter()
            .find_map(|change| match change {
                Change::Transcript { thread, timeline } if thread == "lead" => Some(timeline),
                _ => None,
            })
            .expect("bulk history read must emit Change::Transcript");
        assert_eq!(bulk.detail["loading"], false);
        assert_eq!(bulk.detail["ready"], true);
        assert_eq!(
            bulk.detail["reviews"]["turns"]["turn-0"]["plan_text"],
            "Ship the fix"
        );
        assert_eq!(bulk.items.len(), bulk_turns + 1);

        apply_remote(&mut replica, delta);
        let t = replica.transcript("lead").unwrap();
        assert!(
            t.is_ready(),
            "replica must be ready after bulk history read"
        );
        assert!(
            !t.is_loading(),
            "replica must not regress back to loading after Change::Transcript"
        );
        assert_eq!(
            json!(&t.reviews)["turns"]["turn-0"]["plan_text"],
            "Ship the fix"
        );
        assert_eq!(t.len(), TAIL_ITEMS);
        assert!(t.has_older());
    }
}
