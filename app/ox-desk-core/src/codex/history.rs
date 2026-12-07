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
    #[serde(deserialize_with = "linked_thread")]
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
    #[serde(deserialize_with = "linked_thread")]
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

fn linked_thread<'de, D: Deserializer<'de>, T: From<ThreadRow>>(de: D) -> Result<T, D::Error> {
    catalog_row(Value::deserialize(de)?)
        .map_err(serde::de::Error::custom)?
        .map(T::from)
        .ok_or_else(|| serde::de::Error::custom("Codex subagent has no recorded parent"))
}

pub(super) fn catalog_row(value: Value) -> serde_json::Result<Option<ThreadRow>> {
    let source = &value["source"];
    let mut subagent = subagent_source(source).is_some()
        || guardian_source(field(&value, "threadSource", "thread_source").as_str());
    let mut parent = field(&value, "parentThreadId", "parent_thread_id")
        .as_str()
        .and_then(nonblank)
        .or_else(|| spawn_parent(source))
        .map(str::to_owned);

    // Some Codex versions index spawn edges but omit Guardian lineage from thread/list
    // and thread/read. The first journal record has the original session metadata.
    if parent.is_none()
        && (subagent || source.is_null() || source.as_str() == Some("unknown"))
        && let Some(path) = value["path"].as_str().map(Path::new)
        && let Some(meta) = rollout_meta(path)
        && Some(meta.id.as_str()) == value["id"].as_str()
    {
        subagent |= subagent_source(&meta.source).is_some()
            || guardian_source(meta.thread_source.as_deref());
        parent = meta
            .parent_thread_id
            .as_deref()
            .and_then(nonblank)
            .or_else(|| spawn_parent(&meta.source))
            .map(str::to_owned);
    }

    if parent
        .as_deref()
        .is_some_and(|p| Some(p) == value["id"].as_str())
    {
        parent = None;
    }
    if subagent && parent.is_none() {
        return Ok(None);
    }
    let mut row: ThreadRow = serde_json::from_value(value)?;
    row.parent_thread_id = parent;
    Ok(Some(row))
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
    thread_source: Option<String>,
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

#[derive(Debug)]
pub struct ThreadPage {
    pub data: Vec<ThreadRow>,
    pub next_cursor: Option<String>,
    pub(crate) unlinked_subagents: Vec<String>,
}

impl<'de> Deserialize<'de> for ThreadPage {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct WirePage {
            data: Vec<Value>,
            next_cursor: Option<String>,
        }
        let wire = WirePage::deserialize(de)?;
        let mut page = Self {
            data: Vec::with_capacity(wire.data.len()),
            next_cursor: wire.next_cursor,
            unlinked_subagents: vec![],
        };
        for row in wire.data {
            let id = row["id"].as_str().map(str::to_owned);
            match catalog_row(row) {
                Ok(Some(row)) => page.data.push(row),
                Ok(None) => page.unlinked_subagents.extend(id),
                // A stale or partially migrated row must not discard the page.
                Err(_) => (),
            }
        }
        Ok(page)
    }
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
        let page: ThreadPage = serde_json::from_value(json!({
            "data":[guardian, row("orphan", json!({"subAgent":"review"})),
                row("human", json!("cli"))], "nextCursor":"next"
        }))
        .unwrap();
        assert_eq!(page.next_cursor.as_deref(), Some("next"));
        assert_eq!(page.unlinked_subagents, ["orphan"]);
        assert_eq!(page.data.len(), 2);
        assert_eq!(page.data[0].parent_thread_id.as_deref(), Some("lead"));
        assert_eq!(page.data[1].id, "human");
        assert_eq!(page.data[1].title(), "Guardian review");
        assert_eq!(page.data[1].parent_thread_id, None);

        let mut older = guardian.clone();
        older["source"] = json!("unknown");
        assert_eq!(
            catalog_row(older)
                .unwrap()
                .unwrap()
                .parent_thread_id
                .as_deref(),
            Some("lead")
        );

        let Reply::Read(read, _) =
            Reply::decode(Some(Method::Read), json!({"thread":guardian})).unwrap()
        else {
            panic!("expected thread/read reply")
        };
        assert_eq!(read.thread.parent_thread_id.as_deref(), Some("lead"));

        let notice = |thread| {
            Frame::decode(
                &serde_json::to_vec(&json!({
                    "method":"thread/started","params":{"thread":thread}
                }))
                .unwrap(),
                |_| None,
            )
            .unwrap()
        };
        assert!(
            matches!(notice(guardian), Frame::Notice(Notification::Started(row))
            if row.parent_thread_id.as_deref() == Some("lead"))
        );
        assert!(matches!(
            notice(row("orphan", json!({"subagent":{"other":"guardian"}}))),
            Frame::Notice(Notification::UnlinkedSubagent(id)) if id == "orphan"
        ));
    }

    #[test]
    fn explicit_parent_takes_precedence_and_older_spawn_source_supplies_lineage() {
        let mut spawned = row(
            "spawned",
            json!({"subAgent":{"thread_spawn":{
                "parent_thread_id":"spawn-parent"
            }}}),
        );
        let parent = |value| catalog_row(value).unwrap().unwrap().parent_thread_id;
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
        assert!(catalog_row(guardian).unwrap().is_none());
    }
}
