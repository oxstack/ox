//! A retired second engine's conversations join the primary's ledger, so the
//! release that replaced both serves them alone.
//!
//! The primary does this before its engine opens the ledger, with the second
//! engine stopped. Every step can run again: after a crash, the next start
//! repeats the takeover from where it stopped.
use crate::durable::Ledger;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub(crate) const SECONDARY: &str = "session-generations/secondary";
/// The last retired engine's directory, kept for diagnosis. Its records are in
/// the primary's ledger.
const ABSORBED: &str = "session-generations/absorbed";
pub(super) const SELECTION: &str = "session-generation.json";
const OWNERS: &str = "session-owners-v1";
/// Native session storage kept in the engine's own state directory: Oxa's
/// session files, one per session. Claude Code and Codex keep theirs in the
/// user's home, which both engines share, and OpenCode routes stay with the
/// primary during an update (`bridge::primary_only`).
const NATIVE: [&str; 1] = ["oxa"];

/// Whether the stopped or running engine in `other` can be taken over now.
/// `WouldBlock` with the reason when it cannot.
pub(crate) fn check(state: &Path, other: &Path) -> io::Result<()> {
    if !other.join(crate::durable::LEDGER).exists() && !other.join(crate::durable::QUEUES).exists()
    {
        return Ok(());
    }
    let mut ours = Ledger::open(state)?;
    let theirs = Ledger::open(other)?;
    ours.merged_queues(&theirs)?;
    ours.data.absorb(theirs.data).map_err(blocked)?;
    for dir in NATIVE {
        if let Some(path) = conflict(&other.join(dir), &state.join(dir))? {
            return Err(blocked(format!(
                "both releases keep {}, which cannot be merged",
                path.display()
            )));
        }
    }
    Ok(())
}

fn blocked(why: String) -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        format!("The other host release cannot retire yet: {why}"),
    )
}

/// A file both trees hold with different contents. Caches are rebuilt, so they
/// never conflict.
fn conflict(from: &Path, to: &Path) -> io::Result<Option<PathBuf>> {
    let entries = match fs::read_dir(from) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            if entry.file_name() == "cache" {
                continue;
            }
            if let Some(path) = conflict(&entry.path(), &target)? {
                return Ok(Some(path));
            }
            continue;
        }
        let ours = match fs::metadata(&target) {
            Ok(ours) => ours,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if ours.len() != entry.metadata()?.len() || fs::read(&target)? != fs::read(entry.path())? {
            return Ok(Some(target));
        }
    }
    Ok(None)
}

fn merge_checkpoints(state: &Path, other: &Path) -> io::Result<()> {
    let root = other.join("checkpoints");
    if !root.try_exists()? {
        return Ok(());
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = "turn-checkpoints-v1.json";
        let from = entry.path().join(name);
        if !from.try_exists()? {
            continue;
        }
        let dir = state.join("checkpoints").join(entry.file_name());
        ox_host_service::private_directory(&dir)?;
        let target = dir.join(name);
        let read = |path: &Path| -> io::Result<Vec<serde_json::Value>> {
            Ok(serde_json::from_slice(&fs::read(path)?)?)
        };
        let mut points = if target.try_exists()? {
            read(&target)?
        } else {
            Vec::new()
        };
        for point in read(&from)? {
            if !points.iter().any(|p| {
                p["reference"] == point["reference"]
                    || (p["turn"].as_str().is_some_and(|t| !t.is_empty())
                        && p["turn"] == point["turn"])
            }) {
                points.push(point);
            }
        }
        points.sort_by_key(|p| std::cmp::Reverse(p["timestamp"].as_u64()));
        ox_desk_core::state_file::write_json(&target, &points)?;
    }
    Ok(())
}

/// Merge the stopped engine's state in `other` into the primary's `state`.
/// `WouldBlock` when that engine holds work another host waits on.
pub(crate) fn merge(state: &Path, other: &Path) -> io::Result<()> {
    check(state, other)?;
    merge_checkpoints(state, other)?;
    // Sidecars can exist before the first ledger or queue write.
    crate::engine::review_guide::absorb(state, other)?;
    crate::engine::review_guide::absorb_files(
        state,
        other,
        &[
            crate::engine::fleet::FILE,
            crate::engine::evidence::FILE,
            crate::durable::STEPS,
        ],
    )?;
    crate::engine::pr_watch::absorb_sidecar(state, other)?;
    crate::repo_config::absorb_sidecar(state, other)?;
    crate::engine::quota_resume::absorb_sidecar(state, other)?;
    merge_memory_sidecar(state, other)?;
    if !other.join(crate::durable::LEDGER).exists() && !other.join(crate::durable::QUEUES).exists()
    {
        return Ok(());
    }
    let theirs = Ledger::open(other)?;
    let mut ours = Ledger::open(state)?;
    let queues = ours.merged_queues(&theirs)?;
    let mut merged = ours.data.clone();
    merged.absorb(theirs.data).map_err(blocked)?;
    // Conversations' native storage first: a listed conversation always has it.
    for dir in NATIVE {
        copy_missing(&other.join(dir), &state.join(dir))?;
    }
    ours.change(|data| *data = merged)?;
    ours.write_queues(queues)?;
    // A committed move whose destination was away resumes from its bundle.
    for dir in [
        "action-receipts-v1",
        "handoff-exports",
        crate::move_bundle::OUTGOING,
    ] {
        copy_missing(&other.join(dir), &state.join(dir))?;
    }
    let mut worktrees = crate::worktrees::load(state);
    let before = worktrees.len();
    worktrees.extend(crate::worktrees::load(other));
    if worktrees.len() != before {
        crate::worktrees::save(state, &worktrees)?;
    }
    merge_moves(state, other)
}

/// Retire the merged directory and the routing records that pointed into it.
/// The records go before the selection: without a selection every conversation
/// belongs to the primary, and a later second engine must not find them.
pub(crate) fn finish(state: &Path) -> io::Result<()> {
    let other = state.join(SECONDARY);
    if other.exists() {
        let absorbed = state.join(ABSORBED);
        match fs::remove_dir_all(&absorbed) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => (),
        }
        fs::rename(&other, &absorbed)?;
    }
    clear_owners(state)?;
    for file in [
        SELECTION,
        "release-deadline-secondary.json",
        "finish-generation-update.json",
    ] {
        match fs::remove_file(state.join(file)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => (),
        }
    }
    fs::File::open(state)?.sync_all()
}

pub(super) fn clear_owners(state: &Path) -> io::Result<()> {
    let owners = state.join(OWNERS);
    let entries = match fs::read_dir(&owners) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let path = entry?.path();
        if path.is_file() {
            fs::remove_file(path)?;
        }
    }
    fs::File::open(&owners)?.sync_all()
}

/// Receipts and handoff exports are one file per key; a key never changes owner.
fn copy_missing(from: &Path, to: &Path) -> io::Result<()> {
    let entries = match fs::read_dir(from) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    ox_host_service::private_directory(to)?;
    for entry in entries {
        let entry = entry?;
        let target: PathBuf = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_missing(&entry.path(), &target)?;
            continue;
        }
        if target.exists() {
            continue;
        }
        let mut copy = tempfile::NamedTempFile::new_in(to)?;
        io::copy(&mut fs::File::open(entry.path())?, copy.as_file_mut())?;
        copy.as_file().sync_all()?;
        match copy.persist_noclobber(&target) {
            Ok(_) => (),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.error),
        }
    }
    fs::File::open(to)?.sync_all()
}

/// If a secondary generation directory wrote a separate `memory.json`, absorb
/// every record (including `LocalOnly` entries, tombstones, provenance, and
/// unknown fields) into the primary store, propagating any failure so the
/// secondary directory is retained until durable absorption succeeds.
fn merge_memory_sidecar(state: &Path, other: &Path) -> io::Result<()> {
    let from = other.join("memory.json");
    if !from.try_exists()? {
        return Ok(());
    }
    let to = state.join("memory.json");
    let other_store = ox_memory::MemoryStore::open(&from);
    let primary_store = ox_memory::MemoryStore::open(&to);
    primary_store
        .absorb_generation_store(&other_store)
        .map_err(|err| {
            io::Error::other(format!("Failed to absorb generation memory store: {err}"))
        })?;
    fs::File::open(state)?.sync_all()
}

/// Session moves are keyed by operation. Unread fields stay as written.
fn merge_moves(state: &Path, other: &Path) -> io::Result<()> {
    const FILE: &str = "session-moves-v1.json";
    let read = |dir: &Path| -> io::Result<Option<serde_json::Value>> {
        match fs::File::open(dir.join(FILE)) {
            Ok(f) => Ok(Some(serde_json::from_reader(io::BufReader::new(f))?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    };
    let Some(theirs) = read(other)? else {
        return Ok(());
    };
    let merged = match read(state)? {
        None => theirs,
        Some(mut ours) => {
            if ours.get("host") != theirs.get("host") {
                return Err(io::Error::other(
                    "The other host release recorded moves for another host",
                ));
            }
            let (Some(mine), Some(more)) = (
                ours.get_mut("moves").and_then(|m| m.as_object_mut()),
                theirs.get("moves").and_then(|m| m.as_object()),
            ) else {
                return Err(io::Error::other("Unreadable session move ledger"));
            };
            let before = mine.len();
            for (id, record) in more {
                mine.entry(id.clone()).or_insert_with(|| record.clone());
            }
            if mine.len() == before {
                return Ok(());
            }
            ours
        }
    };
    let mut file = tempfile::NamedTempFile::new_in(state)?;
    serde_json::to_writer(file.as_file_mut(), &merged)?;
    file.as_file().sync_all()?;
    file.persist(state.join(FILE)).map_err(|e| e.error)?;
    fs::File::open(state)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn scope(project: &str) -> Value {
        json!({"project": project, "route": ox_desk_core::runtime::Route::CODEX_SUBSCRIPTION})
    }
    fn session(id: &str) -> Value {
        json!({"id": id, "title": id, "parent": null, "updated_at": 1, "active": false})
    }
    fn ledger(dir: &Path, data: Value) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join(crate::durable::LEDGER), data.to_string()).unwrap();
    }
    fn sessions(state: &Path) -> Vec<(String, Vec<String>)> {
        let ledger = Ledger::open(state).unwrap();
        let mut found: Vec<_> = serde_json::to_value(&ledger.data).unwrap()["scopes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["scope"]["project"].as_str().unwrap().to_owned(),
                    s["sessions"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|r| r["id"].as_str().unwrap().to_owned())
                        .collect(),
                )
            })
            .collect();
        found.sort();
        found
    }

    #[test]
    fn checkpoint_only_takeover_is_repeatable_and_preserves_primary_entries() {
        let root = tempfile::tempdir().unwrap();
        let state = root.path();
        let other = state.join(SECONDARY);
        let path = "checkpoints/digest/turn-checkpoints-v1.json";
        for (base, items) in [
            (state, json!([{"turn":"a","reference":"primary"}])),
            (
                other.as_path(),
                json!([{"turn":"a","reference":"other"},{"turn":"b","reference":"second","future":1}]),
            ),
        ] {
            ox_host_service::private_directory(base.join(path).parent().unwrap()).unwrap();
            fs::write(base.join(path), items.to_string()).unwrap();
        }
        merge(state, &other).unwrap();
        merge(state, &other).unwrap();
        finish(state).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(state.join(path)).unwrap()).unwrap(),
            json!([{"turn":"a","reference":"primary"},{"turn":"b","reference":"second","future":1}])
        );
    }

    #[test]
    fn queue_only_takeover_checks_conflicts_before_writing() {
        let root = tempfile::tempdir().unwrap();
        let state = root.path();
        let other = state.join(SECONDARY);
        fs::create_dir_all(&other).unwrap();
        let route = serde_json::from_value(scope("/a")).unwrap();
        let save = |dir: &Path, text: &str| {
            Ledger::open(dir)
                .unwrap()
                .save_queue(
                    &route,
                    "t",
                    &[ox_desk_core::mentions::QueuedPrompt {
                        id: "q".into(),
                        text: text.into(),
                        ..Default::default()
                    }],
                    None,
                )
                .unwrap();
        };
        save(&other, "secondary");
        assert!(!other.join(crate::durable::LEDGER).exists());
        check(state, &other).unwrap();
        merge(state, &other).unwrap();
        let read = || {
            Ledger::open(state).unwrap().restore_queues(&route).0["t"][0]
                .text
                .clone()
        };
        assert_eq!(read(), "secondary");
        save(state, "primary");
        for result in [check(state, &other), merge(state, &other)] {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::WouldBlock);
        }
        assert_eq!(read(), "primary");
    }

    #[test]
    fn prompt_queues_survive_legacy_rewrites_and_interrupted_takeover() {
        use ox_desk_core::mentions::QueuedPrompt;
        let root = tempfile::tempdir().unwrap();
        let state = root.path();
        let other = state.join(SECONDARY);
        let route = serde_json::from_value(scope("/a")).unwrap();
        let legacy = |id| {
            let mut row = session(id);
            row["worker"] = json!(false);
            json!({"scopes":[{"scope": scope("/a"), "sessions":[row],"pending":[]}],"reserved":4096})
        };
        let prompt = |id: &str| QueuedPrompt {
            id: id.into(),
            text: format!("for {id}"),
            ..Default::default()
        };
        for (dir, thread) in [(state, "p"), (other.as_path(), "s")] {
            ledger(dir, legacy(thread));
            let mut db = Ledger::open(dir).unwrap();
            assert_eq!(db.restore_queues(&route), (Default::default(), false));
            assert_eq!(
                serde_json::to_value(&db.data.scopes[0]).unwrap(),
                legacy(thread)["scopes"][0]
            );
            db.save_queue(
                &route,
                thread,
                &[prompt(thread)],
                (thread == "s").then(|| thread.into()),
            )
            .unwrap();
            assert_eq!(
                fs::read_to_string(dir.join(crate::durable::LEDGER)).unwrap(),
                legacy(thread).to_string()
            );
            // A rolled-back host knows only the original ownership file.
            ledger(dir, legacy(thread));
        }
        check(state, &other).unwrap();
        for _ in 0..2 {
            merge(state, &other).unwrap();
            let (queues, uncertain) = Ledger::open(state).unwrap().restore_queues(&route);
            assert!(uncertain);
            assert_eq!(queues.len(), 2);
            assert_eq!(queues["p"], [prompt("p")]);
            assert_eq!(queues["s"], [prompt("s")]);
        }
        finish(state).unwrap();
        let mut db = Ledger::open(state).unwrap();
        db.save_queue(&route, "p", &[], None).unwrap();
        merge(state, &other).unwrap();
        let (queues, _) = Ledger::open(state).unwrap().restore_queues(&route);
        assert_eq!(queues.len(), 1);
        assert_eq!(queues["s"], [prompt("s")]);
    }

    #[test]
    fn a_retired_engines_conversations_join_the_primary_once() {
        let root = tempfile::tempdir().unwrap();
        let state = root.path();
        let other = state.join(SECONDARY);
        ledger(
            state,
            json!({"scopes": [{"scope": scope("/a"), "sessions": [session("p1")], "pending": []}],
                   "reserved": 4096}),
        );
        ledger(
            &other,
            json!({"scopes": [
                       {"scope": scope("/a"), "sessions": [session("g1")], "pending": ["t"]},
                       {"scope": scope("/b"), "sessions": [session("g2")], "pending": []}],
                   "grants": [{"scope": scope("/b"), "session": "g2", "granted_at": 5}],
                   "worker_notices": {"next": 3, "pending": [{"id": 2, "scope": scope("/b"),
                       "session": "g2", "job": 77, "status": "done", "text": "finished",
                       "submitted": false, "announced": false}]},
                   "reserved": 8192}),
        );
        // A YOLO request the second engine was asking.
        let asking = ox_desk_core::origin::Origin {
            linked: None,
            relation: ox_desk_core::origin::Relation::Worker,
            parent: ox_desk_core::origin::ParentRef {
                project: "/b".into(),
                scope: None,
                session: Some("g2".into()),
                runtime: None,
            },
            launch: "helper:test".into(),
            by_operator: false,
            runtime: ox_desk_core::runtime::Runtime::Codex,
            route: ox_desk_core::runtime::Route::CODEX_SUBSCRIPTION,
            mode: ox_desk_core::origin::WorkerMode::Session,
            job_id: 41,
            requested: ox_desk_core::origin::Ceiling::Read,
            ceiling: ox_desk_core::origin::Ceiling::Read,
            source: None,
            started: None,
            decided: None,
            yolo: None,
            handoff: None,
            requested_model: None,
            pinned_model: None,
        };
        let mut data: Value =
            serde_json::from_str(&fs::read_to_string(other.join(crate::durable::LEDGER)).unwrap())
                .unwrap();
        data["asking"] = json!([asking]);
        ledger(&other, data);
        fs::create_dir_all(other.join("action-receipts-v1")).unwrap();
        fs::write(other.join("action-receipts-v1/abc"), "receipt").unwrap();
        // A committed move whose destination was away still has its bundle.
        fs::create_dir_all(other.join("outgoing-session-moves/m")).unwrap();
        fs::write(
            other.join("outgoing-session-moves/m/manifest.json"),
            "bundle",
        )
        .unwrap();
        fs::write(
            other.join("session-moves-v1.json"),
            json!({"host": uuid::Uuid::nil(), "moves": {"m": {"kept": true}}}).to_string(),
        )
        .unwrap();
        for _ in 0..2 {
            // A crash after the merge repeats it on the next start.
            merge(state, &other).unwrap();
        }
        assert_eq!(
            sessions(state),
            vec![
                ("/a".into(), vec!["g1".into(), "p1".into()]),
                ("/b".into(), vec!["g2".into()]),
            ]
        );
        let data = serde_json::to_value(&Ledger::open(state).unwrap().data).unwrap();
        assert_eq!(data["grants"].as_array().unwrap().len(), 1);
        assert_eq!(data["asking"], json!([asking]));
        let pending = data["worker_notices"]["pending"].as_array().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["job"], 77);
        assert!(
            data["worker_notices"]["next"].as_u64().unwrap() > pending[0]["id"].as_u64().unwrap()
        );
        assert_eq!(
            fs::read_to_string(state.join("action-receipts-v1/abc")).unwrap(),
            "receipt"
        );
        assert_eq!(
            fs::read_to_string(state.join("outgoing-session-moves/m/manifest.json")).unwrap(),
            "bundle"
        );
        let moves: Value =
            serde_json::from_slice(&fs::read(state.join("session-moves-v1.json")).unwrap())
                .unwrap();
        assert_eq!(moves["moves"]["m"], json!({"kept": true}));

        // The records and the selection go; the directory is kept aside.
        let owners = crate::rolling::ownership::Ownership::open(state).unwrap();
        owners
            .bind(
                &serde_json::from_value(scope("/b")).unwrap(),
                "native",
                "g2",
                crate::rolling::ownership::Slot::Secondary,
            )
            .unwrap();
        fs::write(state.join(SELECTION), "{}").unwrap();
        finish(state).unwrap();
        assert!(!other.exists());
        assert!(state.join(ABSORBED).join(crate::durable::LEDGER).exists());
        assert!(!state.join(SELECTION).exists());
        assert_eq!(owners.thread_owner("g2").unwrap(), None);
        // A crash after the move finishes the same way.
        finish(state).unwrap();
        merge(state, &other).unwrap();
    }

    #[test]
    fn an_engine_with_a_linked_worker_is_not_taken_over() {
        let root = tempfile::tempdir().unwrap();
        let state = root.path();
        let other = state.join(SECONDARY);
        ledger(state, json!({"scopes": [], "reserved": 0}));
        ledger(
            &other,
            json!({"scopes": [{"scope": scope("/b"), "sessions": [session("g2")], "pending": []}],
                   "worker_notices": {"linked": [{"id": 1, "job": 9, "status": "done", "preview": ""}]},
                   "reserved": 0}),
        );
        let error = merge(state, &other).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(sessions(state).is_empty());
    }

    #[test]
    fn oxa_conversations_move_with_the_ledger() {
        let root = tempfile::tempdir().unwrap();
        let state = root.path();
        let other = state.join(SECONDARY);
        ledger(state, json!({"scopes": [], "reserved": 0}));
        ledger(
            &other,
            json!({"scopes": [{"scope": scope("/b"), "sessions": [session("g2")], "pending": []}],
                   "reserved": 0}),
        );
        let write = |path: PathBuf, text: &str| {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(path.parent().unwrap())
                .unwrap();
            fs::write(path, text).unwrap();
        };
        // Each release ran Oxa sessions on the same route.
        write(other.join("oxa/route/g2.json"), "second");
        write(state.join("oxa/route/p1.json"), "primary");
        check(state, &other).unwrap();
        merge(state, &other).unwrap();
        finish(state).unwrap();
        let read = |path: &str| fs::read_to_string(state.join(path)).unwrap();
        assert_eq!(read("oxa/route/g2.json"), "second");
        assert_eq!(read("oxa/route/p1.json"), "primary");
        assert_eq!(sessions(state), vec![("/b".into(), vec!["g2".into()])]);

        // A file both releases hold differently cannot be merged: the second
        // engine keeps serving its conversations, and nothing moves.
        let other = state.join(SECONDARY);
        ledger(
            &other,
            json!({"scopes": [{"scope": scope("/c"), "sessions": [session("g3")], "pending": []}],
                   "reserved": 0}),
        );
        write(other.join("oxa/route/p1.json"), "changed");
        write(other.join("oxa/route/g3.json"), "third");
        let error = check(state, &other).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(
            merge(state, &other).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(!state.join("oxa/route/g3.json").exists());
        assert_eq!(sessions(state), vec![("/b".into(), vec!["g2".into()])]);
    }

    #[test]
    fn memory_absorption_preserves_local_only_tombstones_provenance_unknown_fields_and_propagates_errors()
     {
        use ox_memory::{Kind, MemoryProvenance, MemoryStore, NewMemory, Scope, Sensitivity};

        let root = tempfile::tempdir().unwrap();
        let state = root.path();
        let other = state.join(SECONDARY);
        fs::create_dir_all(&other).unwrap();

        let primary_store = MemoryStore::open(state.join("memory.json"));
        let secondary_store = MemoryStore::open(other.join("memory.json"));

        // 1. Primary holds an entry that Secondary later tombstones, plus a LocalOnly entry.
        let doomed = primary_store
            .upsert(NewMemory {
                id: None,
                scope: Scope::Global,
                kind: Kind::Preference,
                sensitivity: Sensitivity::Private,
                text: "Obsolete preference to be forgotten on secondary.".into(),
                tags: vec![],
                pin: false,
                source_host: "host-1".into(),
            })
            .unwrap()
            .entry()
            .clone();
        let primary_local = primary_store
            .upsert(NewMemory {
                id: None,
                scope: Scope::Host("host-1".into()),
                kind: Kind::Fact,
                sensitivity: Sensitivity::LocalOnly,
                text: "Primary LocalOnly GPU calibration.".into(),
                tags: vec!["gpu".into()],
                pin: true,
                source_host: "host-1".into(),
            })
            .unwrap()
            .entry()
            .clone();

        // Seed Secondary from Primary, then on Secondary:
        // - tombstone `doomed`,
        // - add a NEW `LocalOnly` entry with provenance + unknown JSON field!
        fs::copy(state.join("memory.json"), other.join("memory.json")).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        secondary_store.forget(&doomed.id, "host-1").unwrap();
        let sec_local = secondary_store
            .upsert_with_provenance(
                NewMemory {
                    id: None,
                    scope: Scope::Host("host-1".into()),
                    kind: Kind::Fact,
                    sensitivity: Sensitivity::LocalOnly,
                    text: "Secondary LocalOnly NDK path.".into(),
                    tags: vec!["android".into()],
                    pin: true,
                    source_host: "host-1".into(),
                },
                MemoryProvenance {
                    source_run: Some("sec-turn-1".into()),
                    verified_at: Some(1_770_000_000),
                    verified_host: Some("host-1".into()),
                    applies_to_capability: Some("linux".into()),
                },
            )
            .unwrap()
            .entry()
            .clone();

        let mut sec_raw: Value =
            serde_json::from_slice(&fs::read(other.join("memory.json")).unwrap()).unwrap();
        sec_raw["future_store_meta"] = json!("keep-me");
        for entry_val in sec_raw["entries"].as_array_mut().unwrap() {
            if entry_val["id"] == sec_local.id {
                entry_val["future_entry_field"] = json!({"tier": "v2"});
            }
        }
        fs::write(
            other.join("memory.json"),
            serde_json::to_vec_pretty(&sec_raw).unwrap(),
        )
        .unwrap();

        // 2. Corrupt secondary memory.json MUST fail `merge(state, &other)` so `finish` is not run
        //    and `other` is retained intact!
        let saved_valid = fs::read(other.join("memory.json")).unwrap();
        fs::write(other.join("memory.json"), b"{corrupt json").unwrap();
        assert!(
            merge(state, &other).is_err(),
            "corrupt secondary memory.json must fail absorption rather than silently dropping data"
        );
        assert!(
            other.join("memory.json").exists(),
            "secondary directory must remain untouched when merge returns Err"
        );

        // 3. Restore valid secondary store, run `merge` + `finish`, and verify LocalOnly,
        //    tombstone, provenance, and unknown fields all survived in Primary!
        fs::write(other.join("memory.json"), &saved_valid).unwrap();
        merge(state, &other).unwrap();
        finish(state).unwrap();

        let active = primary_store
            .list(None, None, Sensitivity::LocalOnly)
            .unwrap();
        assert!(
            active.iter().all(|e| e.id != doomed.id),
            "secondary tombstone must retire primary entry"
        );
        assert!(
            active.iter().any(|e| e.id == primary_local.id),
            "primary LocalOnly entry must survive"
        );
        let absorbed_local = active
            .iter()
            .find(|e| e.id == sec_local.id)
            .expect("secondary LocalOnly entry must survive generation absorption");
        assert_eq!(absorbed_local.sensitivity, Sensitivity::LocalOnly);
        assert_eq!(absorbed_local.source_run.as_deref(), Some("sec-turn-1"));
        assert_eq!(absorbed_local.verified_at, Some(1_770_000_000));
        assert_eq!(
            absorbed_local.applies_to_capability.as_deref(),
            Some("linux")
        );
        assert_eq!(
            absorbed_local.extra.get("future_entry_field"),
            Some(&json!({"tier": "v2"}))
        );
        let merged_raw: Value =
            serde_json::from_slice(&fs::read(state.join("memory.json")).unwrap()).unwrap();
        assert_eq!(merged_raw["future_store_meta"], json!("keep-me"));
    }
}
