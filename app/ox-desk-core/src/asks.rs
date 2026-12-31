//! Runtime-neutral approval sheets, choices, and form fields.
use crate::runtime::RequestId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io};

#[derive(Clone, Debug, Serialize)]
#[serde(transparent)]
pub struct Answer(pub(crate) Value);

#[derive(Debug)]
pub struct Decision {
    pub label: String,
    pub detail: Option<String>,
    pub(crate) answer: Answer,
}
impl Decision {
    pub(crate) fn new(label: impl Into<String>, answer: Value) -> Self {
        Self {
            label: label.into(),
            detail: None,
            answer: Answer(answer),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub id: String,
    pub question: String,
    pub header: String,
    #[serde(default)]
    pub is_other: bool,
    #[serde(default)]
    pub is_secret: bool,
    #[serde(default)]
    pub multi_select: bool,
    pub options: Option<Vec<Choice>>,
}
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Choice {
    pub label: String,
    pub description: String,
}

pub const SECRET_REQUEST_PREFIX: &str = "ox-secret-";
pub const DEFAULT_SECRET_TTL_SECONDS: u64 = 900;
pub const MAX_SECRET_BYTES: usize = 64 * 1024;

/// Validate an optional environment variable hint (`[A-Z0-9_]+`, 1..=128 bytes).
pub fn valid_secret_env_var(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// Metadata displayed on Desktop and Mobile for a pending `request_ox_secret` ask.
/// Never carries a secret value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SecretPrompt {
    pub label: String,
    pub purpose: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_var: Option<String>,
    /// Seconds before the host overwrites and unlinks the `0600` temp file (`0` = session lifetime).
    pub ttl_seconds: u64,
}

/// Redacted secret buffer whose `Debug` output never reveals its bytes and whose
/// backing storage is overwritten with volatile zeros on `zeroize()` and `Drop`.
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Overwrite the in-memory UTF-8 byte buffer with zeros before clearing it.
    pub fn zeroize(&mut self) {
        // SAFETY: clearing and writing zero bytes preserves valid UTF-8 invariants.
        let bytes = unsafe { self.0.as_mut_vec() };
        zeroize_byte_vec(bytes);
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        self.zeroize();
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("\"[REDACTED]\"")
    }
}

/// Overwrite every allocated byte of `bytes` with volatile zeros and clear its length.
pub fn zeroize_byte_vec(bytes: &mut Vec<u8>) {
    bytes.clear();
    let cap = bytes.capacity();
    let ptr = bytes.as_mut_ptr();
    for idx in 0..cap {
        // SAFETY: `ptr` spans the vector's owned heap allocation `0..cap`.
        unsafe {
            std::ptr::write_volatile(ptr.add(idx), 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Byte buffer whose backing allocation is volatile-zeroed whenever cleared or dropped.
#[derive(Default)]
pub struct ZeroizingBytes(pub Vec<u8>);

impl ZeroizingBytes {
    pub fn clear_and_zeroize(&mut self) {
        zeroize_byte_vec(&mut self.0);
    }
}

impl std::ops::Deref for ZeroizingBytes {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for ZeroizingBytes {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for ZeroizingBytes {
    fn drop(&mut self) {
        zeroize_byte_vec(&mut self.0);
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for SecretString {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        <String as schemars::JsonSchema>::schema_name()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        <String as schemars::JsonSchema>::json_schema(generator)
    }
}

pub fn choice_selected(value: &str, label: &str, multi_select: bool) -> bool {
    if multi_select {
        value.split(", ").any(|choice| choice == label)
    } else {
        value == label
    }
}

/// Build the answer string understood by the existing request protocol.
pub fn toggle_choice(value: &str, label: &str, multi_select: bool) -> String {
    if !multi_select {
        return label.to_owned();
    }
    let mut choices: Vec<_> = value
        .split(", ")
        .filter(|choice| !choice.is_empty())
        .collect();
    if let Some(index) = choices.iter().position(|choice| *choice == label) {
        choices.remove(index);
    } else {
        choices.push(label);
    }
    choices.join(", ")
}

/// One OpenCode answer, as its list of choices, read from a field that holds what
/// `toggle_choice` and the keyboard wrote. Empty text is a skipped question. A single
/// answer stays exactly as typed. Among several, an option's label is kept whole even
/// where it contains the separator.
pub fn structured_answer(value: &str, question: &Question) -> Vec<String> {
    if value.trim().is_empty() {
        return Vec::new();
    }
    if !question.multi_select {
        return vec![value.to_owned()];
    }
    let labels = question.options.as_deref().unwrap_or_default();
    let mut answers: Vec<String> = Vec::new();
    let mut rest = value;
    while !rest.is_empty() {
        let label = labels
            .iter()
            .map(|choice| choice.label.as_str())
            .filter(|label| {
                rest.strip_prefix(label)
                    .is_some_and(|after| after.is_empty() || after.starts_with(", "))
            })
            .max_by_key(|label| label.len());
        let taken = label.unwrap_or_else(|| rest.split(", ").next().unwrap_or(rest));
        rest = rest[taken.len()..]
            .strip_prefix(", ")
            .unwrap_or(&rest[taken.len()..]);
        if !taken.trim().is_empty() && !answers.iter().any(|answer| answer == taken) {
            answers.push(taken.to_owned());
        }
    }
    answers
}

#[cfg(test)]
#[test]
fn a_structured_answer_keeps_whole_labels_and_typed_text() {
    let question = |multi_select| Question {
        id: "q".into(),
        question: "Where?".into(),
        header: String::new(),
        is_other: true,
        is_secret: false,
        multi_select,
        options: Some(
            ["North", "North, East", "South"]
                .map(|label| Choice {
                    label: label.into(),
                    description: String::new(),
                })
                .into(),
        ),
    };
    let multi = question(true);
    assert_eq!(
        structured_answer("North, East, South, from here", &multi),
        ["North, East", "South", "from here"]
    );
    assert_eq!(
        structured_answer("North, South, North", &multi),
        ["North", "South"]
    );
    assert!(structured_answer(" ", &multi).is_empty());
    assert_eq!(
        structured_answer(" From here, continue ", &question(false)),
        [" From here, continue "]
    );
}

#[cfg(test)]
#[test]
fn multi_select_adds_and_removes_choices_in_the_existing_answer_format() {
    let answer = toggle_choice("First", "Second", true);
    assert_eq!(answer, "First, Second");
    assert!(choice_selected(&answer, "First", true));
    assert_eq!(toggle_choice(&answer, "First", true), "Second");
    assert_eq!(toggle_choice(&answer, "Single", false), "Single");
}

#[cfg(test)]
#[test]
fn a_lock_screen_pair_needs_two_distinct_existing_decisions_and_no_questions() {
    let pair = LockScreenDecisions {
        allow_once: 0,
        deny: 1,
    };
    assert_eq!(pair.validate(2, 0), Some(pair));
    assert_eq!(
        LockScreenDecisions {
            allow_once: 1,
            deny: 0,
        }
        .validate(2, 0)
        .map(|p| (p.allow_once, p.deny)),
        Some((1, 0))
    );
    assert_eq!(pair.validate(1, 0), None, "deny index is out of bounds");
    assert_eq!(
        pair.validate(3, 0),
        None,
        "a third choice makes the ask ineligible, even for indices 0 and 1"
    );
    assert_eq!(
        LockScreenDecisions {
            allow_once: 1,
            deny: 1,
        }
        .validate(2, 0),
        None,
        "the pair must name distinct decisions"
    );
    assert_eq!(
        pair.validate(2, 1),
        None,
        "questions have no lock-screen pair"
    );
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CommandApproval {
    pub command: String,
    pub cwd: Option<std::path::PathBuf>,
    pub decline: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_once: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_execution: Option<CodexApprovalExecution>,
}

/// Execution metadata from a native Codex command approval.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CodexApprovalExecution {
    /// A sole native unknown command action that can corroborate the command.
    pub action: Option<String>,
    /// Whether the offered decision that stops execution also cancels the turn.
    pub cancels_turn: bool,
}

/// Exact decision indices a lock-screen approval action may send: the one that
/// allows this action once and the one that denies it. The host sets this only
/// when the runtime offered exactly those two machine decisions and no other
/// choice, and never by reading their labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LockScreenDecisions {
    pub allow_once: usize,
    pub deny: usize,
}

impl LockScreenDecisions {
    /// The pair stands only when the ask offers exactly those two decisions,
    /// they are distinct and in bounds, and there are no questions to answer.
    pub fn validate(self, decisions: usize, questions: usize) -> Option<Self> {
        (decisions == 2
            && questions == 0
            && self.allow_once != self.deny
            && self.allow_once < decisions
            && self.deny < decisions)
            .then_some(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ElicitKind {
    String,
    Boolean,
    Integer,
    Number,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ElicitField {
    pub(crate) id: String,
    pub(crate) kind: ElicitKind,
    pub(crate) required: bool,
}

#[derive(Debug)]
pub struct Ask {
    /// A reply to an asynchronous Codex message is sent as ordinary user input.
    pub(crate) reply_as_message: bool,
    /// Non-empty when this form answers an MCP `ServerMethod::Elicit` request.
    pub(crate) elicit_fields: Vec<ElicitField>,
    pub command: Option<CommandApproval>,
    pub id: RequestId,
    pub thread: Option<String>,
    pub turn: Option<String>,
    pub item: Option<String>,
    pub(crate) title: String,
    pub detail: String,
    pub questions: Vec<Question>,
    pub(crate) decisions: Vec<Decision>,
    /// The exact stock allow-once/deny pair the host proved, if any.
    pub(crate) lock_screen: Option<LockScreenDecisions>,
    /// Present when this ask requests a masked secret via `request_ox_secret`.
    pub secret: Option<Box<SecretPrompt>>,
}
/// Request-id prefix of the approval the host raises for a worker that waits
/// for YOLO acceptance on its parent session (see the host's yolo module).
pub const YOLO_REQUEST_PREFIX: &str = "ox-yolo-";

impl Ask {
    pub fn secret_prompt(&self) -> Option<&SecretPrompt> {
        self.secret.as_deref()
    }
    pub fn decisions(&self) -> &[Decision] {
        &self.decisions
    }
    /// The exact allow-once/deny pair a lock-screen action may send, when the
    /// host proved it and it still matches this ask's decisions and questions.
    pub fn lock_screen(&self) -> Option<LockScreenDecisions> {
        self.lock_screen
            .and_then(|pair| pair.validate(self.decisions.len(), self.questions.len()))
    }
    /// Whether this approval is a worker waiting for YOLO acceptance.
    pub fn waits_for_yolo(&self) -> bool {
        matches!(&self.id, RequestId::Text(id) if id.starts_with(YOLO_REQUEST_PREFIX))
    }
    pub fn title(&self) -> &str {
        &self.title
    }
    pub(crate) fn form_answer(&self, values: &[String]) -> io::Result<Answer> {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Choose an answer for every question",
            )
        };
        if self.questions.is_empty() || self.questions.len() != values.len() {
            return Err(invalid());
        }
        if !self.elicit_fields.is_empty() {
            if self.elicit_fields.len() != values.len() {
                return Err(invalid());
            }
            let mut content = serde_json::Map::new();
            for ((field, q), value) in self.elicit_fields.iter().zip(&self.questions).zip(values) {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    if field.required {
                        return Err(invalid());
                    }
                    continue;
                }
                let encoded = match field.kind {
                    ElicitKind::String => {
                        if !q.is_other
                            && q.options.as_ref().is_some_and(|opts| {
                                !opts.is_empty() && !opts.iter().any(|opt| opt.label == *value)
                            })
                        {
                            return Err(invalid());
                        }
                        Value::String(value.clone())
                    }
                    ElicitKind::Boolean => match trimmed {
                        "true" => Value::Bool(true),
                        "false" => Value::Bool(false),
                        _ => return Err(invalid()),
                    },
                    ElicitKind::Integer => json!(trimmed.parse::<i64>().map_err(|_| invalid())?),
                    ElicitKind::Number => {
                        let parsed = trimmed
                            .parse::<f64>()
                            .ok()
                            .filter(|n| n.is_finite())
                            .ok_or_else(invalid)?;
                        json!(parsed)
                    }
                };
                content.insert(field.id.clone(), encoded);
            }
            return Ok(Answer(json!({"action": "accept", "content": content})));
        }
        let mut answers = BTreeMap::new();
        for (q, value) in self.questions.iter().zip(values) {
            if value.trim().is_empty()
                || (!q.is_other
                    && q.options.as_ref().is_some_and(|opts| {
                        !opts.is_empty() && !opts.iter().any(|opt| opt.label == *value)
                    }))
            {
                return Err(invalid());
            }
            answers.insert(&q.id, json!({"answers":[value]}));
        }
        Ok(Answer(json!({"answers":answers})))
    }
}
