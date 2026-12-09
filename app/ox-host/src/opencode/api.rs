//! The `/api` contract that OpenCode 2 serves in place of the OpenCode 1
//! session API. Replies are translated to the shapes the route controller
//! already projects, so one controller serves both generations. Every
//! operation here was read from the real 2.4.4 server before it was parsed,
//! and `desktop/tests/opencode_host_runtime.py` runs the controller on it.

use super::{
    Adapter, Decision, Error, HistoryEntry, HistoryPage, IO_TIMEOUT, NativeSession,
    PermissionRequest, Result,
    asks::{FormField, NativeQuestion, QuestionRequest},
    check_id, shell_directory,
};
use ox_desk_core::asks::Choice;
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    time::Instant,
};

/// A session can run delegated work in child sessions. This bounds one walk
/// from a session to its root.
const MAX_ANCESTORS: usize = 32;
/// Reads that may be needed to fill one history page with messages.
const HISTORY_READS: usize = 8;

#[derive(Deserialize)]
struct Data<T> {
    data: T,
}

#[derive(Deserialize)]
struct Info {
    #[allow(dead_code)]
    version: String,
}

#[derive(Deserialize)]
struct Location {
    directory: PathBuf,
}

#[derive(Deserialize)]
struct SessionInfo {
    id: String,
    #[serde(rename = "parentID")]
    parent_id: Option<String>,
    location: Location,
}

impl From<SessionInfo> for NativeSession {
    fn from(info: SessionInfo) -> Self {
        Self {
            id: info.id,
            directory: info.location.directory,
            parent_id: info.parent_id,
        }
    }
}

#[derive(Deserialize)]
struct Messages {
    data: Vec<Value>,
    #[serde(default)]
    cursor: Cursor,
}

#[derive(Default, Deserialize)]
struct Cursor {
    next: Option<String>,
}

#[derive(Deserialize)]
struct Permission {
    id: String,
    #[serde(rename = "sessionID")]
    session_id: String,
    action: String,
    resources: Vec<String>,
    #[serde(default)]
    metadata: Value,
    source: Option<Value>,
}

#[derive(Deserialize)]
struct Form {
    id: String,
    #[serde(rename = "sessionID")]
    session_id: String,
    #[serde(default)]
    metadata: Value,
    #[serde(default)]
    fields: Vec<Value>,
}

#[derive(Deserialize)]
struct Interrupted {
    #[allow(dead_code)]
    interrupted: bool,
}

/// The text part of an assistant message. Stock numbers the text blocks of a
/// message in its live events and lists them in the same order in history.
pub(super) fn text_part(message: &str, ordinal: u64) -> String {
    format!("prt_{}_{ordinal}", message.trim_start_matches("msg_"))
}

fn reasoning_part(message: &str, ordinal: u64) -> String {
    format!(
        "prt_{}_reasoning_{ordinal}",
        message.trim_start_matches("msg_")
    )
}

impl Adapter {
    /// OpenCode 2 answers the OpenCode 1 health path with its web page. Its own
    /// server description decides whether this contract is present.
    pub(super) fn offers_api(&self) -> bool {
        self.json::<Info>(
            "check server health",
            Method::GET,
            &["api", "info"],
            &[],
            None,
        )
        .is_ok()
    }

    /// The server reports its project and its config sources. It has no
    /// operation that reports its state directory.
    pub(super) fn api_attest(&self) -> Result<()> {
        let location: Location = self.json(
            "attest the route's project",
            Method::GET,
            &["api", "location"],
            &[],
            None,
        )?;
        let sources: Vec<Value> = self.json(
            "attest the route's profile",
            Method::GET,
            &["api", "config"],
            &[],
            None,
        )?;
        // The helper points the server at a launch directory that it creates
        // inside this profile's config root.
        let config = self.profile.config_home();
        if location.directory != self.profile.owner().project()
            || !sources.iter().any(|source| {
                source["type"] == "directory"
                    && source["path"]
                        .as_str()
                        .is_some_and(|path| PathBuf::from(path).parent() == Some(&config))
            })
        {
            return Err(Error::OwnerMismatch);
        }
        Ok(())
    }

    pub(super) fn api_create(&self, title: &str, rules: Option<Value>) -> Result<NativeSession> {
        let mut body = json!({
            "title": title,
            "model": { "providerID": "ox", "id": self.profile.owner().billing_alias() },
        });
        if let Some(rules) = rules {
            body["permissions"] = rules;
        }
        let created: Data<SessionInfo> = self.json(
            "create a session",
            Method::POST,
            &["api", "session"],
            &[],
            Some(body),
        )?;
        Ok(created.data.into())
    }

    pub(super) fn api_session(&self, id: &str) -> Result<NativeSession> {
        let found: Data<SessionInfo> = self.json(
            "reopen the session",
            Method::GET,
            &["api", "session", id],
            &[],
            None,
        )?;
        Ok(found.data.into())
    }

    /// Stock returns the original item when the same ID is sent again.
    pub(super) fn api_prompt(
        &self,
        session: &str,
        message: &str,
        text: &str,
        images: &[ox_desk_core::mentions::ImageInput],
    ) -> Result<()> {
        let mut body = json!({ "id": message, "text": text });
        if !images.is_empty() {
            let mut files = Vec::with_capacity(images.len());
            for image in images {
                let (mime, data) = image.read_base64()?;
                files.push(json!({
                    "uri": format!("data:{mime};base64,{data}"),
                    "name": image.label(),
                    "source": { "type": "inline" },
                }));
            }
            body["files"] = json!(files);
        }
        let accepted: Data<Value> = self.json(
            "send a prompt",
            Method::POST,
            &["api", "session", session, "prompt"],
            &[],
            Some(body),
        )?;
        if accepted.data["id"] != message || accepted.data["sessionID"] != session {
            return Err(Error::InvalidResponse(
                "OpenCode accepted a different prompt",
            ));
        }
        Ok(())
    }

    /// `resume: false` holds the message until the prompt that follows runs.
    pub(super) fn api_synthetic(&self, session: &str, text: &str) -> Result<()> {
        let accepted: Data<Value> = self.json(
            "add context",
            Method::POST,
            &["api", "session", session, "synthetic"],
            &[],
            Some(json!({ "text": text, "resume": false })),
        )?;
        if accepted.data["sessionID"] != session {
            return Err(Error::InvalidResponse(
                "OpenCode added context to a different session",
            ));
        }
        Ok(())
    }

    fn messages(&self, session: &str, query: &[(&str, &str)]) -> Result<Messages> {
        self.json(
            "read session history",
            Method::GET,
            &["api", "session", session, "message"],
            query,
            None,
        )
    }

    pub(super) fn api_history(
        &self,
        session: &str,
        limit: usize,
        before: Option<&str>,
    ) -> Result<HistoryPage> {
        // Stock also lists records that are not messages, such as the end of
        // a run. Read on until the page holds `limit` messages, asking each
        // time for exactly the missing number so the cursor stays exact.
        let mut newest_first = Vec::new();
        let mut cursor = before.map(str::to_owned);
        let mut exhausted = false;
        for _ in 0..HISTORY_READS {
            let missing = limit - newest_first.len();
            if missing == 0 {
                break;
            }
            let count = missing.to_string();
            // A cursor carries its own order, and stock refuses both together.
            let query = [
                ("limit", count.as_str()),
                cursor
                    .as_deref()
                    .map_or(("order", "desc"), |cursor| ("cursor", cursor)),
            ];
            let page = self.messages(session, &query)?;
            if page.data.len() > missing {
                return Err(Error::InvalidResponse(
                    "OpenCode history contained records outside the requested page or session",
                ));
            }
            exhausted = page.data.len() < missing || page.cursor.next.is_none();
            newest_first.extend(page.data.into_iter().filter(is_message));
            if exhausted {
                break;
            }
            cursor = page.cursor.next;
        }
        // Stock returns a cursor after the oldest record too, so look behind it.
        let older = match cursor {
            Some(cursor) if !exhausted && !newest_first.is_empty() => {
                let next = self.messages(session, &[("limit", "1"), ("cursor", &cursor)])?;
                (!next.data.is_empty()).then_some(cursor)
            }
            _ => None,
        };
        // An assistant message does not name the prompt it answers. The page
        // can start inside a turn, whose prompt is then the nearest older one.
        let opens_inside_turn = newest_first
            .last()
            .is_some_and(|oldest| oldest["type"] != "user");
        let prompt = match (&older, opens_inside_turn) {
            (Some(cursor), true) => self
                .messages(
                    session,
                    &[("limit", "1"), ("type", "user"), ("cursor", cursor)],
                )?
                .data
                .first()
                .and_then(|message| message["id"].as_str().map(str::to_owned)),
            _ => None,
        };
        Ok(HistoryPage {
            entries: entries(session, newest_first, prompt)?,
            before: older,
        })
    }

    /// In a stable order, so one turn's sessions are always checked alike.
    fn api_active(&self) -> Result<BTreeSet<String>> {
        let active: Data<HashMap<String, Value>> = self.json(
            "read session status",
            Method::GET,
            &["api", "session", "active"],
            &[],
            None,
        )?;
        Ok(active.data.into_keys().collect())
    }

    pub(super) fn api_statuses(&self) -> Result<()> {
        self.api_active().map(drop)
    }

    /// Whether `session` is `root` or was started, directly or through other
    /// sessions, by `root`.
    fn api_within(&self, session: &str, root: &str, deadline: Instant) -> Result<bool> {
        let mut current = session.to_owned();
        for _ in 0..MAX_ANCESTORS {
            if current == root {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Err(Error::InvalidResponse(
                    "OpenCode task ownership could not be verified in time",
                ));
            }
            match self.api_session(&current) {
                Ok(NativeSession {
                    parent_id: Some(parent),
                    ..
                }) => current = parent,
                Ok(_)
                | Err(Error::NativeStatus {
                    status: StatusCode::NOT_FOUND,
                    ..
                }) => return Ok(false),
                Err(error) => return Err(error),
            }
        }
        Ok(false)
    }

    /// The running sessions of one turn: the session itself and the child
    /// sessions it delegated to. Stock runs those in the background.
    fn api_running(&self, root: &str) -> Result<Vec<String>> {
        let deadline = Instant::now() + IO_TIMEOUT;
        let mut running = Vec::new();
        for session in self.api_active()? {
            if self.api_within(&session, root, deadline)? {
                running.push(session);
            }
        }
        Ok(running)
    }

    pub(super) fn api_is_idle(&self, root: &str) -> Result<bool> {
        Ok(self.api_running(root)?.is_empty())
    }

    pub(super) fn api_interrupt(&self, root: &str) -> Result<()> {
        for session in self.api_running(root)? {
            check_id(&session, "ses_")?;
            match self.json::<Interrupted>(
                "abort the turn",
                Method::POST,
                &["api", "session", &session, "interrupt"],
                &[],
                None,
            ) {
                Ok(_)
                | Err(Error::NativeStatus {
                    status: StatusCode::NOT_FOUND,
                    ..
                }) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub(super) fn api_permissions(&self) -> Result<Vec<PermissionRequest>> {
        let pending: Data<Vec<Permission>> = self.json(
            "list pending permissions",
            Method::GET,
            &["api", "permission", "request"],
            &[],
            None,
        )?;
        Ok(pending
            .data
            .into_iter()
            .map(|ask| {
                let input = self.tool_input(&ask);
                permission(ask, input)
            })
            .collect())
    }

    /// A shell approval lists one resource per simple command. The command as
    /// the model wrote it is the input of the tool call that asked.
    fn tool_input(&self, ask: &Permission) -> Option<Value> {
        let source = ask.source.as_ref()?;
        let (message, call) = (source["messageID"].as_str()?, source["id"].as_str()?);
        if ask.action != "shell"
            || source["type"] != "tool"
            || check_id(&ask.session_id, "ses_").is_err()
            || check_id(message, "msg_").is_err()
        {
            return None;
        }
        let found: Data<Value> = self
            .json(
                "read the tool call of a permission",
                Method::GET,
                &["api", "session", &ask.session_id, "message", message],
                &[],
                None,
            )
            .ok()?;
        v2_shell_input(&found.data, message, call).cloned()
    }

    pub(super) fn api_reply(&self, session: &str, request: &str, decision: Decision) -> Result<()> {
        let decision = match decision {
            Decision::AllowOnce => "once",
            Decision::AllowAlways => "always",
            Decision::Reject => "reject",
        };
        self.request(
            "resolve a permission",
            Method::POST,
            &["api", "session", session, "permission", request, "reply"],
            &[],
            Some(json!({ "decision": decision })),
            (StatusCode::NO_CONTENT, Some(IO_TIMEOUT)),
        )?;
        Ok(())
    }

    /// Stock asks its questions through forms. Other forms have no OX view.
    pub(super) fn api_questions(&self) -> Result<Vec<QuestionRequest>> {
        let pending: Data<Vec<Form>> = self.json(
            "list pending questions",
            Method::GET,
            &["api", "form"],
            &[],
            None,
        )?;
        Ok(pending.data.into_iter().filter_map(question).collect())
    }

    pub(super) fn api_answer_question(
        &self,
        ask: &QuestionRequest,
        values: Option<&[Vec<String>]>,
    ) -> Result<()> {
        let form = ["api", "session", ask.session_id(), "form", ask.id()];
        let (method, path, body) = match values {
            Some(values) => {
                let answer: serde_json::Map<String, Value> = ask
                    .fields
                    .iter()
                    .zip(values)
                    // Stock reads a missing field as an unanswered question.
                    .filter(|(_, chosen)| !chosen.is_empty())
                    .map(|(field, chosen)| {
                        let value = if field.multiple {
                            json!(chosen)
                        } else {
                            json!(chosen[0])
                        };
                        (field.key.clone(), value)
                    })
                    .collect();
                let mut path = form.to_vec();
                path.push("reply");
                (Method::POST, path, Some(json!({ "answer": answer })))
            }
            None => (Method::DELETE, form.to_vec(), None),
        };
        let result = self.request(
            "resolve a question",
            method,
            &path,
            &[],
            body,
            (StatusCode::NO_CONTENT, Some(IO_TIMEOUT)),
        );
        match result {
            // A settled form is no longer pending.
            Err(Error::NativeStatus {
                operation,
                status: StatusCode::CONFLICT,
            }) => Err(Error::NativeStatus {
                operation,
                status: StatusCode::NOT_FOUND,
            }),
            result => result.map(drop),
        }
    }

    pub(super) fn api_owns(&self, session: &str, root: &str, deadline: Instant) -> Result<bool> {
        self.api_within(session, root, deadline)
    }
}

fn v2_shell_input<'a>(found: &'a Value, message: &str, call: &str) -> Option<&'a Value> {
    if found["id"] != message {
        return None;
    }
    let mut tools = found["content"]
        .as_array()?
        .iter()
        .filter(|content| content["type"] == "tool" && content["id"] == call);
    let tool = tools.next()?;
    (tools.next().is_none() && tool["name"] == "shell").then(|| &tool["state"]["input"])
}

fn permission(ask: Permission, input: Option<Value>) -> PermissionRequest {
    // OpenCode 2 names the shell tool `shell`. The controller shows a command
    // approval for `bash`, with the command and its directory.
    let shell = ask.action == "shell";
    let mut metadata = ask.metadata;
    let reviewed_workdir = input
        .as_ref()
        .filter(|input| {
            shell
                && input["command"].is_string()
                && (metadata["command"].is_null() || metadata["command"] == input["command"])
        })
        .and_then(|input| shell_directory(input, None));
    if shell && metadata["command"].is_null() {
        let input = input.unwrap_or_default();
        let command = match (input["command"].as_str(), ask.resources.as_slice()) {
            (Some(command), _) => Some(command),
            (None, [command]) => Some(command.as_str()),
            _ => None,
        };
        if let Some(command) = command {
            metadata = json!({ "command": command, "workdir": input["workdir"] });
        }
    }
    PermissionRequest {
        id: ask.id,
        session_id: ask.session_id,
        permission: if shell { "bash".into() } else { ask.action },
        patterns: ask.resources,
        tool: ask.source,
        metadata,
        reviewed_workdir,
    }
}

fn question(form: Form) -> Option<QuestionRequest> {
    if form.metadata["kind"] != "question" {
        return None;
    }
    let mut fields = Vec::new();
    let mut questions = Vec::new();
    for field in &form.fields {
        let multiple = match field["type"].as_str()? {
            "multiselect" => true,
            "string" => false,
            _ => return None,
        };
        let options: Vec<Choice> = field["options"]
            .as_array()
            .map(|options| {
                options
                    .iter()
                    .filter_map(|option| {
                        Some(Choice {
                            label: option["value"].as_str()?.to_owned(),
                            description: option["description"].as_str().unwrap_or("").to_owned(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        fields.push(FormField {
            key: field["key"].as_str()?.to_owned(),
            multiple,
        });
        questions.push(NativeQuestion {
            question: field["description"].as_str().unwrap_or("").to_owned(),
            header: field["title"].as_str().unwrap_or("").to_owned(),
            options,
            multiple,
            custom: field["custom"].as_bool(),
        });
    }
    Some(QuestionRequest::form(
        form.id,
        form.session_id,
        questions,
        fields,
    ))
}

fn is_message(record: &Value) -> bool {
    matches!(
        record["type"].as_str(),
        Some("user" | "assistant" | "synthetic")
    )
}

/// Stock lists the newest message first and marks where a run ended. The
/// controller reads oldest first and finds a turn by the prompt it answers.
fn entries(
    session: &str,
    newest_first: Vec<Value>,
    prompt: Option<String>,
) -> Result<Vec<HistoryEntry>> {
    let mut prompt = prompt;
    let mut entries = Vec::new();
    for message in newest_first.into_iter().rev() {
        let Some(id) = message["id"].as_str() else {
            return Err(Error::InvalidResponse(
                "OpenCode history contained a record without an identifier",
            ));
        };
        check_id(id, "msg_")?;
        let part = |part: &str, fields: Value| {
            let mut part = json!({ "id": part, "sessionID": session, "messageID": id });
            if let (Some(part), Some(fields)) = (part.as_object_mut(), fields.as_object()) {
                part.extend(fields.clone());
            }
            part
        };
        let user = |synthetic: bool| {
            let mut parts = vec![part(
                &text_part(id, 0),
                json!({ "type": "text", "text": message["text"], "synthetic": synthetic }),
            )];
            if !synthetic && let Some(files) = message["files"].as_array() {
                for (index, file) in files.iter().enumerate() {
                    parts.push(part(
                        &format!("prt_{}_file_{index}", id.trim_start_matches("msg_")),
                        json!({
                            "type": "file",
                            "mime": file["mime"],
                            "filename": file["name"],
                        }),
                    ));
                }
            }
            HistoryEntry {
                info: json!({
                    "id": id, "sessionID": session, "role": "user", "time": message["time"],
                }),
                parts,
            }
        };
        match message["type"].as_str() {
            Some("user") => {
                prompt = Some(id.to_owned());
                entries.push(user(false));
            }
            // What stock tells the model about its own background work.
            Some("synthetic") => entries.push(user(true)),
            Some("assistant") => {
                let mut info = json!({
                    "id": id, "sessionID": session, "role": "assistant",
                    "time": message["time"], "finish": message["finish"],
                });
                if let Some(prompt) = &prompt {
                    info["parentID"] = json!(prompt);
                }
                if !message["tokens"].is_null() {
                    info["tokens"] = message["tokens"].clone();
                }
                let error = &message["error"];
                if !error.is_null() {
                    // An interrupt, a declined tool and a dismissed question
                    // all end the step as aborted.
                    let name = match error["type"].as_str() {
                        Some("aborted") => "MessageAbortedError",
                        Some(name) => name,
                        None => "UnknownError",
                    };
                    let detail = error["message"]
                        .as_str()
                        .or_else(|| error.as_str())
                        .map(|m| json!(m))
                        .unwrap_or(Value::Null);
                    info["error"] = json!({ "name": name, "data": { "message": detail } });
                }
                let mut texts = 0;
                let mut reasonings = 0;
                let parts = message["content"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|content| match content["type"].as_str()? {
                        "text" => {
                            texts += 1;
                            Some(part(
                                &text_part(id, texts - 1),
                                json!({ "type": "text", "text": content["text"] }),
                            ))
                        }
                        "reasoning" | "thinking" => {
                            let text = content["text"]
                                .as_str()
                                .or_else(|| content["thinking"].as_str())?;
                            if text.is_empty() {
                                return None;
                            }
                            reasonings += 1;
                            Some(part(
                                &reasoning_part(id, reasonings - 1),
                                json!({ "type": "reasoning", "text": text }),
                            ))
                        }
                        "tool" => {
                            let call = content["id"].as_str()?;
                            Some(part(
                                &format!("prt_{}_{call}", id.trim_start_matches("msg_")),
                                json!({
                                    "type": "tool", "tool": content["name"], "callID": call,
                                    "state": tool_state(&content["state"]),
                                }),
                            ))
                        }
                        _ => None,
                    })
                    .collect();
                entries.push(HistoryEntry { info, parts });
            }
            _ => {}
        }
    }
    Ok(entries)
}

fn tool_state(state: &Value) -> Value {
    let status = match state["status"].as_str() {
        Some("streaming") | None => "pending",
        Some(status) => status,
    };
    let mut translated = json!({
        "status": status, "input": state["input"], "metadata": state["metadata"],
    });
    if let Some(content) = state["content"].as_array() {
        let output: Vec<_> = content
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect();
        translated["output"] = json!(output.join("\n"));
    }
    if let Some(message) = state["error"]["message"].as_str() {
        translated["error"] = json!(message);
    }
    translated
}

/// OpenCode 2 events in the shapes of OpenCode 1: the live text of an
/// assistant message, the asks, and the end of a run. The controller
/// reconciles everything else through history.
pub(super) fn event(raw: &Value) -> Option<super::Event> {
    let id = raw["id"].as_str()?.to_owned();
    let data = &raw["data"];
    let session = || data["sessionID"].as_str();
    let text = || {
        let message = data["assistantMessageID"].as_str()?;
        Some((message, text_part(message, data["ordinal"].as_u64()?)))
    };
    let (name, properties) = match raw["type"].as_str()? {
        "server.connected" => ("server.connected", data.clone()),
        "session.text.started" | "session.text.ended" => {
            let (message, part) = text()?;
            let ended = raw["type"] == "session.text.ended";
            (
                "message.part.updated",
                json!({ "sessionID": session()?, "part": {
                    "id": part, "sessionID": session()?, "messageID": message, "type": "text",
                    "text": if ended { data["text"].clone() } else { json!("") },
                    "time": if ended { json!({ "end": raw["created"] }) } else { json!({}) },
                }}),
            )
        }
        "session.text.delta" => {
            let (message, part) = text()?;
            (
                "message.part.delta",
                json!({
                    "sessionID": session()?, "messageID": message, "partID": part,
                    "field": "text", "delta": data["delta"],
                }),
            )
        }
        "session.reasoning.started" | "session.reasoning.ended" => {
            let message = data["assistantMessageID"].as_str()?;
            let part = reasoning_part(message, data["ordinal"].as_u64()?);
            let ended = raw["type"] == "session.reasoning.ended";
            (
                "message.part.updated",
                json!({ "sessionID": session()?, "part": {
                    "id": part, "sessionID": session()?, "messageID": message, "type": "reasoning",
                    "text": if ended { data["text"].clone() } else { json!("") },
                    "time": if ended { json!({ "end": raw["created"] }) } else { json!({}) },
                }}),
            )
        }
        "permission.asked" => ("permission.asked", data.clone()),
        "permission.replied" => ("permission.replied", data.clone()),
        "form.created" if data["form"]["metadata"]["kind"] == "question" => {
            ("question.asked", data["form"].clone())
        }
        "form.replied" => ("question.replied", data.clone()),
        "form.cancelled" => ("question.rejected", data.clone()),
        "session.execution.succeeded"
        | "session.execution.failed"
        | "session.execution.interrupted" => ("session.idle", json!({ "sessionID": session()? })),
        _ => return None,
    };
    Some(super::Event {
        id,
        name: name.to_owned(),
        properties,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Records of the real OpenCode 2.4.4 server, cut to the fields read here.
    fn turn() -> Vec<Value> {
        vec![
            json!({"id": "msg_5", "type": "idle", "outcome": "interrupted"}),
            json!({"id": "msg_4", "type": "assistant", "finish": "error",
            "time": {"created": 4, "completed": 5},
            "error": {"type": "aborted", "message": "Step interrupted"},
            "content": [
                {"type": "text", "text": "before"},
                {"type": "tool", "id": "toolu_1", "name": "shell", "state": {
                    "status": "error", "input": {"command": "true"},
                    "error": {"type": "aborted", "message": "The user declined this tool call"}}},
                {"type": "text", "text": "after"},
            ]}),
            json!({"id": "msg_3", "type": "synthetic",
                   "text": "<background-result kind=\"subagent\">done</background-result>"}),
            json!({"id": "msg_2", "type": "assistant", "finish": "tool-calls",
                   "time": {"created": 2, "completed": 3},
                   "content": [{"type": "tool", "id": "toolu_0", "name": "question", "state": {
                       "status": "completed", "input": {},
                       "content": [{"type": "text", "text": "one"}, {"type": "text", "text": "two"}],
                       "metadata": {"answers": [["a"], []]}}}]}),
            json!({"id": "msg_1", "type": "user", "text": "go", "time": {"created": 1}}),
        ]
    }

    #[test]
    fn a_run_is_read_oldest_first_and_bound_to_its_prompt() {
        let entries = entries("ses_1", turn(), None).unwrap();
        let roles: Vec<_> = entries.iter().map(|entry| &entry.info["role"]).collect();
        assert_eq!(roles, ["user", "assistant", "user", "assistant"]);
        // Background results are not prompts and do not start a turn.
        assert_eq!(entries[2].parts[0]["synthetic"], true);
        assert_eq!(entries[1].info["parentID"], "msg_1");
        assert_eq!(entries[3].info["parentID"], "msg_1");
        assert_eq!(entries[1].parts[0]["state"]["output"], "one\ntwo");
        assert_eq!(entries[3].info["error"]["name"], "MessageAbortedError");
        let ids: Vec<_> = entries[3].parts.iter().map(|part| &part["id"]).collect();
        // Text parts carry the ordinal of the live text events.
        assert_eq!(ids, ["prt_4_0", "prt_4_toolu_1", "prt_4_1"]);
        assert_eq!(
            entries[3].parts[1]["state"]["error"],
            "The user declined this tool call"
        );
        assert!(entries.iter().all(|entry| {
            entry.info["sessionID"] == "ses_1"
                && entry.parts.iter().all(|part| {
                    part["sessionID"] == "ses_1" && part["messageID"] == entry.info["id"]
                })
        }));
    }

    #[test]
    fn a_page_that_opens_inside_a_turn_takes_the_prompt_found_behind_it() {
        let mut page = turn();
        page.pop();
        let entries = entries("ses_1", page, Some("msg_0".into())).unwrap();
        assert_eq!(entries[0].info["parentID"], "msg_0");
    }

    #[test]
    fn v2_shell_approval_resolves_only_its_named_tool_call() {
        let input = json!({"command": "sudo -k", "workdir": "/work"});
        let mut message = json!({"id": "msg_1", "content": [
            {"type": "tool", "id": "toolu_other", "name": "shell", "state": {
                "input": {"command": "sudo -v", "workdir": "/other"}}},
            {"type": "tool", "id": "toolu_1", "name": "shell", "state": {"input": input}}
        ]});
        assert_eq!(v2_shell_input(&message, "msg_1", "toolu_1"), Some(&input));
        assert_eq!(v2_shell_input(&message, "msg_2", "toolu_1"), None);
        message["content"][1]["name"] = json!("read");
        assert_eq!(v2_shell_input(&message, "msg_1", "toolu_1"), None);
    }

    #[test]
    fn v2_permission_display_metadata_cannot_supply_an_executable_directory() {
        let ask = || {
            serde_json::from_value(json!({
                "id": "per_1", "sessionID": "ses_1", "action": "shell",
                "resources": ["sudo -k"],
                "metadata": {"command": "sudo -k", "workdir": "/unverified"},
            }))
            .unwrap()
        };
        assert_eq!(permission(ask(), None).reviewed_workdir, None);
        assert_eq!(
            permission(
                ask(),
                Some(json!({"command": "sudo -v", "workdir": "/work"}))
            )
            .reviewed_workdir,
            None
        );
    }

    #[test]
    fn a_shell_approval_is_shown_as_a_command() {
        let shell = |resources: Value| -> Permission {
            serde_json::from_value(json!({
                "id": "per_1", "sessionID": "ses_1", "action": "shell",
                "resources": resources, "save": ["printf *"],
                "source": {"type": "tool", "messageID": "msg_1", "id": "toolu_1"},
            }))
            .unwrap()
        };
        let ask = permission(shell(json!(["printf OK >> allow.txt"])), None);
        assert_eq!(ask.permission, "bash");
        assert_eq!(ask.metadata["command"], "printf OK >> allow.txt");
        assert_eq!(ask.reviewed_workdir, None);
        // Stock lists a compound command as its simple commands.
        let parts = json!(["printf a > x1.txt", "printf b", "cat", "echo done"]);
        let whole = "printf a > x1.txt; printf b | cat && echo done";
        let ask = permission(
            shell(parts.clone()),
            Some(json!({"command": whole, "workdir": "/work"})),
        );
        assert_eq!(ask.metadata["command"], whole);
        assert_eq!(ask.metadata["workdir"], "/work");
        assert_eq!(ask.reviewed_workdir, Some("/work".into()));
        assert_eq!(json!(ask.patterns), parts);
        assert!(permission(shell(parts), None).metadata["command"].is_null());
        let ask = permission(
            serde_json::from_value(json!({
                "id": "per_2", "sessionID": "ses_1", "action": "read", "resources": ["/a/b.txt"],
            }))
            .unwrap(),
            None,
        );
        assert_eq!(ask.permission, "read");
        assert_eq!(ask.patterns, ["/a/b.txt"]);
    }

    #[test]
    fn a_question_form_keeps_its_field_keys_and_other_forms_have_no_view() {
        let form = |kind: &str| -> Form {
            serde_json::from_value(json!({
                "id": "frm_1", "sessionID": "ses_1", "metadata": {"kind": kind},
                "fields": [
                    {"key": "q0", "title": "Options", "description": "Which options?",
                     "type": "multiselect", "custom": true,
                     "options": [{"value": "Red, Blue", "label": "Red, Blue", "description": "Both"}]},
                    {"key": "q1", "title": "Details", "description": "Any detail?",
                     "type": "string", "custom": true, "options": []},
                ],
            }))
            .unwrap()
        };
        let ask = question(form("question")).unwrap();
        assert_eq!(ask.questions.len(), 2);
        assert!(ask.questions[0].multiple && !ask.questions[1].multiple);
        assert_eq!(ask.questions[0].question, "Which options?");
        assert_eq!(ask.questions[0].options[0].label, "Red, Blue");
        assert_eq!(ask.fields[1].key, "q1");
        assert!(question(form("elicitation")).is_none());
    }

    #[test]
    fn only_text_asks_and_run_ends_become_events() {
        let translated = |kind: &str, data: Value| {
            event(&json!({"id": "evt_1", "created": 7, "type": kind, "data": data}))
        };
        let text = json!({"sessionID": "ses_1", "assistantMessageID": "msg_4", "ordinal": 1,
                          "delta": "af", "text": "after"});
        let opened = translated("session.text.started", text.clone()).unwrap();
        assert_eq!(opened.name, "message.part.updated");
        assert_eq!(opened.properties["part"]["text"], "");
        assert!(opened.properties["part"]["time"]["end"].is_null());
        let closed = translated("session.text.ended", text.clone()).unwrap();
        assert_eq!(closed.properties["part"]["id"], "prt_4_1");
        assert_eq!(closed.properties["part"]["text"], "after");
        assert_eq!(closed.properties["part"]["time"]["end"], 7);
        let asked = translated(
            "form.created",
            json!({"form": {"id": "frm_1", "sessionID": "ses_1", "metadata": {"kind": "question"}}}),
        )
        .unwrap();
        assert_eq!(asked.name, "question.asked");
        assert_eq!(asked.properties["sessionID"], "ses_1");
        let ended = translated(
            "session.execution.interrupted",
            json!({"sessionID": "ses_1"}),
        );
        assert_eq!(ended.unwrap().name, "session.idle");
        assert!(translated("session.tool.called", text).is_none());

        let thinking = translated(
            "session.reasoning.ended",
            json!({"sessionID": "ses_1", "assistantMessageID": "msg_4", "ordinal": 0, "text": "Checking files"}),
        )
        .unwrap();
        assert_eq!(thinking.name, "message.part.updated");
        assert_eq!(thinking.properties["part"]["type"], "reasoning");
        assert_eq!(thinking.properties["part"]["text"], "Checking files");
    }

    #[test]
    fn api_entries_preserve_reasoning_parts_and_error_messages() {
        let raw = vec![
            json!({
                "id": "msg_2",
                "type": "assistant",
                "finish": "error",
                "time": {"created": 2, "completed": 3},
                "error": {"type": "provider_error", "message": "Rate limit exceeded (429)"},
                "content": [
                    {"type": "reasoning", "text": "Inspecting retry headers"},
                    {"type": "thinking", "thinking": "Preparing error summary"},
                    {"type": "text", "text": "Could not complete request."}
                ]
            }),
            json!({"id": "msg_1", "type": "user", "text": "Run check", "time": {"created": 1}}),
        ];
        let translated = entries("ses_1", raw, None).unwrap();
        assert_eq!(translated.len(), 2);
        let assistant = &translated[1];
        assert_eq!(assistant.info["error"]["name"], "provider_error");
        assert_eq!(
            assistant.info["error"]["data"]["message"],
            "Rate limit exceeded (429)"
        );
        assert_eq!(assistant.parts.len(), 3);
        assert_eq!(assistant.parts[0]["type"], "reasoning");
        assert_eq!(assistant.parts[0]["text"], "Inspecting retry headers");
        assert_eq!(assistant.parts[1]["type"], "reasoning");
        assert_eq!(assistant.parts[1]["text"], "Preparing error summary");
        assert_eq!(assistant.parts[2]["type"], "text");
    }
}
