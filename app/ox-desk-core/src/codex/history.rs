//! Wire types for opening a thread and paging backward from its newest turn.
use super::items::ThreadItem;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

#[derive(Debug, Deserialize)]
pub struct ReadThread {
    #[serde(skip)]
    pub guardian: bool,
    #[serde(deserialize_with = "native_thread")]
    pub thread: Box<ThreadRow>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumedThread {
    #[serde(
        flatten,
        deserialize_with = "super::access::Permissions::from_settings"
    )]
    pub permissions: super::access::Permissions,
    #[serde(deserialize_with = "native_thread")]
    pub thread: ThreadRow,
    pub model_provider: String,
    pub model: String,
    pub service_tier: Option<String>,
    pub reasoning_effort: Option<String>,
    pub initial_turns_page: Option<TurnPage>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnPage {
    pub data: Vec<Turn>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Turn {
    pub id: String,
    pub status: String,
    #[serde(default, deserialize_with = "items")]
    pub items: Vec<ThreadItem>,
}

fn items<'de, D: Deserializer<'de>>(de: D) -> Result<Vec<ThreadItem>, D::Error> {
    use serde::de::{SeqAccess, Visitor};
    struct Items;
    impl<'de> Visitor<'de> for Items {
        type Value = Vec<ThreadItem>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("thread items")
        }
        fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
            let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0));
            while let Some(value) = seq.next_element::<serde_json::Value>()? {
                if let Some(item) = ThreadItem::decode(&value) {
                    items.push(item);
                }
            }
            Ok(items)
        }
    }
    de.deserialize_seq(Items)
}
#[derive(Clone, Debug, PartialEq, Deserialize, serde::Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct ThreadRow {
    #[serde(skip)]
    pub worker: bool,
    pub parent_thread_id: Option<String>,
    pub agent_nickname: Option<String>,
    pub id: String,
    pub cwd: PathBuf,
    pub model_provider: String,
    pub model: Option<String>,
    pub name: Option<String>,
    #[serde(default)]
    pub preview: String,
    #[serde(skip)]
    pub generated_title: Option<String>,
    #[serde(default)]
    pub updated_at: i64,
    pub status: Option<super::notice::Status>,
    #[serde(skip)]
    pub unread: bool,
    #[serde(skip)]
    pub activity_order: u128,
}
impl ThreadRow {
    pub fn title(&self) -> &str {
        self.name
            .as_deref()
            .and_then(nonblank)
            .or_else(|| self.agent_nickname.as_deref().and_then(nonblank))
            .or_else(|| self.generated_title.as_deref().and_then(nonblank))
            .or_else(|| first_line(&self.preview))
            .unwrap_or("Untitled thread")
    }
}

pub(crate) use crate::transcript::item::{first_line, nonblank};

fn native_thread<'de, D: Deserializer<'de>, T: From<ThreadRow>>(de: D) -> Result<T, D::Error> {
    catalog_row(Value::deserialize(de)?)
        .map(T::from)
        .map_err(serde::de::Error::custom)
}

pub(super) fn catalog_row(value: Value) -> serde_json::Result<ThreadRow> {
    let parent = parent_thread(&value).map(str::to_owned);
    let worker = parent.is_none() && is_subagent(&value);
    let mut row: ThreadRow = serde_json::from_value(value)?;
    row.parent_thread_id = parent;
    row.worker = worker;
    Ok(row)
}

fn parent_thread(value: &Value) -> Option<&str> {
    field(value, "parentThreadId", "parent_thread_id")
        .as_str()
        .and_then(nonblank)
        .or_else(|| spawn_parent(&value["source"]))
        .filter(|parent| Some(*parent) != value["id"].as_str())
}

fn is_subagent(value: &Value) -> bool {
    subagent_source(&value["source"]).is_some()
        || guardian_source(field(value, "threadSource", "thread_source").as_str())
}

/// The local app-server's reader thread supplies this fallback before decoding.
/// Only structurally recognized subagents missing a wire parent need disk I/O.
pub(super) fn enrich_local_thread(value: &mut Value) {
    if !is_subagent(value) || parent_thread(value).is_some() {
        return;
    }
    let Some(path) = value["path"].as_str().map(Path::new) else {
        return;
    };
    let Some(meta) = rollout_meta(path) else {
        return;
    };
    if Some(meta.id.as_str()) == value["id"].as_str()
        && let Some(parent) = meta
            .parent_thread_id
            .as_deref()
            .and_then(nonblank)
            .or_else(|| spawn_parent(&meta.source))
        && parent != meta.id
    {
        value["parentThreadId"] = Value::String(parent.to_owned());
    }
}

fn field<'a>(value: &'a Value, camel: &str, snake: &str) -> &'a Value {
    value
        .get(camel)
        .filter(|v| !v.is_null())
        .unwrap_or(&value[snake])
}

fn subagent_source(source: &Value) -> Option<&Value> {
    let subagent = field(source, "subAgent", "subagent");
    (!subagent.is_null()).then_some(subagent)
}

fn guardian_source(source: Option<&str>) -> bool {
    matches!(source, Some("guardian_review" | "guardianReview"))
}

fn spawn_parent(source: &Value) -> Option<&str> {
    let spawn = field(subagent_source(source)?, "threadSpawn", "thread_spawn");
    field(spawn, "parentThreadId", "parent_thread_id")
        .as_str()
        .and_then(nonblank)
}

#[derive(Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
enum RolloutHeader {
    SessionMeta(RolloutMeta),
}

#[derive(Deserialize)]
struct RolloutMeta {
    id: String,
    #[serde(default)]
    source: Value,
    parent_thread_id: Option<String>,
}

fn rollout_meta(path: &Path) -> Option<RolloutMeta> {
    if !path.is_absolute() || !path.metadata().ok()?.is_file() {
        return None;
    }
    // A rollout starts with one JSONL metadata record. Bound the read and never
    // search subsequent transcript records for a parent.
    const HEADER_LIMIT: u64 = 1024 * 1024;
    let mut reader = BufReader::new(File::open(path).ok()?.take(HEADER_LIMIT));
    let mut header = Vec::new();
    reader.read_until(b'\n', &mut header).ok()?;
    let RolloutHeader::SessionMeta(meta) = serde_json::from_slice(&header).ok()?;
    Some(meta)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadPage {
    #[serde(deserialize_with = "thread_rows")]
    pub data: Vec<ThreadRow>,
    pub next_cursor: Option<String>,
}

// A stale or partially migrated row must not discard the other sessions on this page.
fn thread_rows<'de, D: Deserializer<'de>>(de: D) -> Result<Vec<ThreadRow>, D::Error> {
    let rows = Vec::<serde_json::Value>::deserialize(de)?;
    Ok(rows
        .into_iter()
        .filter_map(|r| catalog_row(r).ok())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex::{frame::Frame, names::Method, notice::Notification, reply::Reply};
    use serde_json::json;
    use std::io::Write;

    fn row(id: &str, source: Value) -> Value {
        json!({"id":id,"cwd":"/project","modelProvider":"openai","source":source,
            "name":"Guardian review"})
    }

    #[test]
    fn guardian_lineage_is_recovered_from_the_first_record_in_lists_reads_and_notices() {
        let mut rollout = tempfile::NamedTempFile::new().unwrap();
        writeln!(
            rollout,
            "{}",
            json!({"type":"session_meta","payload":{
                "id":"guardian","source":{"subagent":{"other":"guardian"}},
                "parent_thread_id":"lead"
            }})
        )
        .unwrap();
        writeln!(rollout, "not session metadata").unwrap();
        let mut guardian = row("guardian", json!({"subAgent":{"other":"guardian"}}));
        guardian["path"] = json!(rollout.path());
        guardian["parentThreadId"] = Value::Null;
        let orphan = row("orphan", json!({"subagent":{"other":"guardian"}}));
        let encoded = |value| serde_json::to_vec(&value).unwrap();
        let list = encoded(json!({"id":1,"result":{
            "data":[guardian, orphan, row("human", json!("cli"))], "nextCursor":"next"
        }}));
        let Frame::Reply {
            result: Ok(Reply::Threads(page)),
            ..
        } = Frame::decode_local(&list, |_| Some(Method::List)).unwrap()
        else {
            panic!("expected catalog page")
        };
        assert_eq!(page.next_cursor.as_deref(), Some("next"));
        assert_eq!(page.data.len(), 3);
        assert_eq!(page.data[0].parent_thread_id.as_deref(), Some("lead"));
        assert!(!page.data[0].worker);
        assert!(page.data[1].worker);
        assert_eq!(page.data[2].title(), "Guardian review");
        assert!(!page.data[2].worker);

        // Pure protocol decoding never opens the supplied path.
        let Frame::Reply {
            result: Ok(Reply::Threads(page)),
            ..
        } = Frame::decode(&list, |_| Some(Method::List)).unwrap()
        else {
            panic!("expected catalog page")
        };
        assert_eq!(page.data[0].parent_thread_id, None);
        assert!(page.data[0].worker);

        let read = encoded(json!({"id":2,"result":{"thread":orphan}}));
        assert!(
            matches!(Frame::decode_local(&read, |_| Some(Method::Read)).unwrap(),
            Frame::Reply { result: Ok(Reply::Read(read, _)), .. } if read.thread.worker)
        );
        let open = encoded(json!({"id":3,"result":{
            "thread":orphan,"model":"gpt-5","modelProvider":"openai"
        }}));
        assert!(
            matches!(Frame::decode_local(&open, |_| Some(Method::Resume)).unwrap(),
            Frame::Reply { result: Ok(Reply::Resume(resume, _)), .. } if resume.thread.worker)
        );
        assert!(
            matches!(Frame::decode_local(&open, |_| Some(Method::ThreadStart)).unwrap(),
            Frame::Reply { result: Ok(Reply::Opened(opened)), .. } if opened.thread.worker)
        );

        let notice = |thread| {
            Frame::decode_local(
                &encoded(json!({
                    "method":"thread/started","params":{"thread":thread}
                })),
                |_| None,
            )
            .unwrap()
        };
        assert!(
            matches!(notice(guardian), Frame::Notice(Notification::Started(row))
            if row.parent_thread_id.as_deref() == Some("lead"))
        );
        assert!(
            matches!(notice(orphan), Frame::Notice(Notification::Started(row))
            if row.worker && row.parent_thread_id.is_none())
        );
    }

    #[test]
    fn explicit_parent_takes_precedence_and_older_spawn_source_supplies_lineage() {
        let mut spawned = row(
            "spawned",
            json!({"subAgent":{"thread_spawn":{
                "parent_thread_id":"spawn-parent"
            }}}),
        );
        let parent = |value| catalog_row(value).unwrap().parent_thread_id;
        assert_eq!(parent(spawned.clone()).as_deref(), Some("spawn-parent"));
        spawned["parentThreadId"] = json!("explicit");
        assert_eq!(parent(spawned).as_deref(), Some("explicit"));
    }

    #[test]
    fn journal_metadata_must_match_the_thread_and_cannot_come_from_a_later_record() {
        let mut rollout = tempfile::NamedTempFile::new().unwrap();
        writeln!(
            rollout,
            "{}",
            json!({"type":"session_meta","payload":{
                "id":"different","parent_thread_id":"wrong"
            }})
        )
        .unwrap();
        writeln!(
            rollout,
            "{}",
            json!({"type":"session_meta","payload":{
                "id":"guardian","parent_thread_id":"also-wrong"
            }})
        )
        .unwrap();
        let mut guardian = row("guardian", json!({"subagent":{"other":"guardian"}}));
        guardian["path"] = json!(rollout.path());
        enrich_local_thread(&mut guardian);
        let guardian = catalog_row(guardian).unwrap();
        assert!(guardian.worker);
        assert!(guardian.parent_thread_id.is_none());
    }
}
