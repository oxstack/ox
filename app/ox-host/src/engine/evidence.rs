//! Only process exit records and typed runtime command completions create facts.
use super::*;
use ox_desk_core::evidence::*;
use std::sync::{Arc, OnceLock, mpsc};
pub(crate) const FILE: &str = "evidence-board-v1.json";

pub(crate) struct Measurement {
    root: PathBuf,
    policy: crate::worktrees::GitDiffPolicy,
    host: String,
    fingerprint: String,
    started: Instant,
}
impl Measurement {
    pub(crate) fn start(
        root: &Path,
        policy: crate::worktrees::GitDiffPolicy,
        host: String,
    ) -> Option<Self> {
        let fingerprint = fingerprint(root, &policy).ok()?;
        Some(Self {
            root: root.to_owned(),
            policy,
            host,
            fingerprint,
            started: Instant::now(),
        })
    }
    pub(crate) fn finish(self, command: String, exit: Option<i32>, output: &str) {
        let Some(exit) = exit else { return };
        let fact = fact(
            &self.host,
            &self.fingerprint,
            &command,
            exit,
            self.started.elapsed().as_millis() as u64,
            output,
        );
        let path = self.policy.state_dir.join(FILE);
        let key = format!("workspace:{}", self.root.display());
        let _ = review_guide::update(&path, |rows| {
            let row = rows.entry(key).or_insert_with(|| json!({"facts":[]}));
            row["updated"] = next_timestamp(row).into();
            if let Some(list) = row["facts"].as_array_mut() {
                list.push(json!(fact));
                trim(list, fact_limit());
            }
        });
    }
    pub(super) fn gate(self, cmd: &str, result: &routines::PreflightOutcome) {
        match result {
            routines::PreflightOutcome::Proceed { gate_output, .. } => self.finish(
                cmd.into(),
                Some(0),
                gate_output.as_deref().unwrap_or_default(),
            ),
            routines::PreflightOutcome::SkippedByGate {
                exit_code, snippet, ..
            } => self.finish(
                cmd.into(),
                *exit_code,
                snippet.as_deref().unwrap_or_default(),
            ),
            _ => {}
        }
    }
}
fn fact(
    host: &str,
    fingerprint: &str,
    cmd: &str,
    exit: i32,
    duration_ms: u64,
    output: &str,
) -> EvidenceFact {
    let kind = if cmd.contains("test") {
        FactKind::TestRun
    } else if cmd.contains("build") {
        FactKind::Build
    } else if cmd.contains("git diff --check") {
        FactKind::DiffCheck
    } else {
        FactKind::Command
    };
    let count = |what: &str| {
        output.lines().rev().find_map(|line| {
            line.split_once(what)?
                .0
                .split_whitespace()
                .last()?
                .parse()
                .ok()
        })
    };
    EvidenceFact {
        extra: Default::default(),
        id: uuid::Uuid::new_v4().to_string(),
        host_id: host.into(),
        snapshot_fingerprint: fingerprint.into(),
        kind,
        command: cmd.into(),
        exit_code: exit,
        passed: count(" passed"),
        failed: count(" failed"),
        duration_ms,
        summary: format!("Exit {exit}"),
        artifact_path: None,
        recorded_at: fleet::now(),
        stale: false,
    }
}
fn merge_missing(current: &mut Value, incoming: &Value) {
    if let (Some(current), Some(incoming)) = (current.as_object_mut(), incoming.as_object()) {
        for (key, value) in incoming {
            current.entry(key).or_insert_with(|| value.clone());
        }
    }
}

pub(super) fn absorb(current: &mut Value, incoming: &Value) {
    if let Some(board) = current.get_mut("board") {
        merge_missing(board, &incoming["board"]);
    }
    for path in ["/facts", "/board/facts", "/board/claims"] {
        let Some(other) = incoming.pointer(path).and_then(Value::as_array) else {
            continue;
        };
        let Some(list) = current.pointer_mut(path).and_then(Value::as_array_mut) else {
            continue;
        };
        let mut ids: HashMap<_, _> = list
            .iter()
            .enumerate()
            .map(|(idx, v)| (v["id"].clone(), idx))
            .collect();
        for item in other {
            if let Some(&idx) = ids.get(&item["id"]) {
                merge_missing(&mut list[idx], item);
            } else {
                ids.insert(item["id"].clone(), list.len());
                list.push(item.clone());
            }
        }
        list.sort_by_key(|v| v["recorded_at"].as_u64());
        trim(
            list,
            if path.ends_with("claims") {
                claim_limit()
            } else {
                fact_limit()
            },
        );
    }
    if !current["facts"].is_array() && !current["board"].is_object() {
        return;
    }
    let updated = next_timestamp(current);
    current["updated"] = updated.into();
    if current["board"].is_object() {
        current["board"]["updated_at"] = updated.into();
    }
}
fn next_timestamp(row: &Value) -> u64 {
    fleet::now().max(
        row["updated"]
            .as_u64()
            .unwrap_or_default()
            .saturating_add(1),
    )
}
pub(super) fn fact_limit() -> usize {
    ox_desk_core::review_guide::limit("OX_EVIDENCE_MAX_FACTS", 512)
}
fn claim_limit() -> usize {
    ox_desk_core::review_guide::limit("OX_EVIDENCE_MAX_CLAIMS", 256)
}
fn trim<T>(items: &mut Vec<T>, max: usize) {
    items.drain(..items.len().saturating_sub(max));
}

fn fingerprint(root: &Path, policy: &crate::worktrees::GitDiffPolicy) -> io::Result<String> {
    if root.join(".git").exists() {
        return fleet::fingerprint(root, policy);
    }
    // Outside a repository, compare file identities and modification metadata.
    // Do not follow links or read the contents of workspace files.
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::MetadataExt;
    let mut hash = Sha256::new();
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        let mut paths = std::fs::read_dir(dir)?
            .map(|e| e.map(|e| e.path()))
            .collect::<io::Result<Vec<_>>>()?;
        paths.sort();
        for path in paths {
            if path.starts_with(&policy.state_dir)
                || path.ends_with(".worktrees")
                || path.ends_with(".git")
            {
                continue;
            }
            let m = path.symlink_metadata()?;
            if m.is_dir() {
                dirs.push(path);
                continue;
            }
            serde_json::to_writer(
                &mut hash,
                &(
                    path,
                    m.ino(),
                    m.len(),
                    m.mtime(),
                    m.mtime_nsec(),
                    m.ctime(),
                    m.ctime_nsec(),
                ),
            )?;
        }
    }
    Ok(format!("workspace:{}", hex::encode(hash.finalize())))
}

type Job = Box<dyn FnOnce() + Send>;
#[derive(Default)]
pub(super) struct Writer {
    queue: Option<mpsc::Sender<Job>>,
    worker: Option<std::thread::JoinHandle<()>>,
    pending: HashMap<(Scope, String, String), Pending>,
}

struct Pending {
    started: Instant,
    snapshot: Arc<OnceLock<String>>,
}

impl Pending {
    fn finish(self, host: &str, item: &wire::TimelineItem) -> Option<EvidenceFact> {
        // A snapshot still in flight could include edits after completion.
        // Keep the same empty, always-stale fingerprint as historical facts.
        let tree = self.snapshot.get().cloned().unwrap_or_default();
        let mut f = command_fact(host, item, self.started.elapsed().as_millis() as u64)?;
        f.stale = tree.is_empty();
        f.snapshot_fingerprint = tree;
        Some(f)
    }
}

impl Writer {
    fn enqueue(&mut self, job: impl FnOnce() + Send + 'static) {
        let queue = self.queue.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel::<Job>();
            self.worker = Some(std::thread::spawn(move || {
                for job in rx {
                    job();
                }
            }));
            tx
        });
        let _ = queue.send(Box::new(job));
    }

    pub(super) fn shutdown(&mut self) {
        // Disconnect first so the worker drains accepted writes and exits.
        self.pending.clear();
        self.queue.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }

    fn start(&mut self, key: (Scope, String, String), policy: crate::worktrees::GitDiffPolicy) {
        if self.pending.contains_key(&key) {
            return;
        }
        let root = key.0.project.clone();
        let snapshot = Arc::new(OnceLock::new());
        let pending = Arc::downgrade(&snapshot);
        self.pending.insert(
            key,
            Pending {
                started: Instant::now(),
                snapshot,
            },
        );
        self.enqueue(move || {
            if let Some(snapshot) = pending.upgrade()
                && let Ok(tree) = fingerprint(&root, &policy)
            {
                let _ = snapshot.set(tree);
            }
        });
    }

    fn submit(
        &mut self,
        scope: Scope,
        owner: String,
        policy: crate::worktrees::GitDiffPolicy,
        facts: Vec<EvidenceFact>,
        claims: Vec<(String, String)>,
    ) {
        self.enqueue(move || {
            let Ok(tree) = fingerprint(&scope.project, &policy) else {
                return;
            };
            let _ = update_board(&policy.state_dir, &scope, &owner, &tree, |board| {
                for mut f in facts {
                    f.stale = f.snapshot_fingerprint != tree;
                    if let Some(old) = board.facts.iter_mut().find(|old| old.id == f.id) {
                        f.extra = std::mem::take(&mut old.extra);
                        *old = f;
                    } else {
                        board.facts.push(f);
                    }
                }
                let mut extras = HashMap::new();
                for (turn, text) in claims {
                    board.claims.retain_mut(|c| {
                        if c.source_turn_id == turn && c.status == ClaimStatus::Stale {
                            extras.insert(c.id.clone(), std::mem::take(&mut c.extra));
                            return false;
                        }
                        true
                    });
                    let first = board.claims.len();
                    board.extract(&turn, &text, fleet::now());
                    for c in &mut board.claims[first..] {
                        if let Some(extra) = extras.remove(&c.id) {
                            c.extra = extra;
                        }
                    }
                }
            });
        });
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.shutdown();
    }
}
fn command_fact(host: &str, item: &wire::TimelineItem, duration: u64) -> Option<EvidenceFact> {
    let c = &item.detail["item"]["CommandExecution"];
    let mut f = fact(
        host,
        "",
        c["command"].as_str()?,
        i32::try_from(c["exit_code"].as_i64()?).ok()?,
        c["duration_ms"].as_u64().unwrap_or(duration),
        c["aggregated_output"].as_str().unwrap_or_default(),
    );
    f.id = serde_json::to_string(&(&item.turn, &item.id)).ok()?;
    Some(f)
}

fn update_board(
    dir: &Path,
    scope: &Scope,
    owner: &str,
    tree: &str,
    edit: impl FnOnce(&mut EvidenceBoard),
) -> io::Result<EvidenceBoard> {
    let key = serde_json::to_string(&(scope, owner))?;
    let mut result = Err(io::Error::other("Invalid evidence board"));
    review_guide::update(&dir.join(FILE), |rows| {
        result = (|| {
            let mut board: EvidenceBoard = match rows.get(&key) {
                Some(row) => serde_json::from_value(row["board"].clone())?,
                None => EvidenceBoard {
                    extra: Default::default(),
                    scope: scope.clone(),
                    thread_id: owner.into(),
                    snapshot_fingerprint: tree.into(),
                    facts: vec![],
                    claims: vec![],
                    updated_at: 0,
                },
            };
            if let Some(row) = rows.get(&format!("workspace:{}", scope.project.display())) {
                for f in serde_json::from_value::<Vec<EvidenceFact>>(row["facts"].clone())? {
                    if !board.facts.iter().any(|old| old.id == f.id) {
                        board.facts.push(f);
                    }
                }
            }
            board.refresh(tree);
            edit(&mut board);
            board.facts.sort_by_key(|f| f.recorded_at);
            trim(&mut board.facts, fact_limit());
            trim(&mut board.claims, claim_limit());
            let row = rows.entry(key).or_insert_with(|| json!({}));
            board.updated_at = next_timestamp(row).max(board.updated_at.saturating_add(1));
            row["updated"] = board.updated_at.into();
            row["board"] = json!(board);
            Ok(board)
        })();
    })?;
    result
}
impl Engine {
    pub(super) fn observe_evidence(
        &mut self,
        scope: &Scope,
        changes: &[Change],
        prior: &HashMap<String, String>,
    ) {
        let live = &self.running[scope];
        for change in changes {
            let (thread, items) = match change {
                Change::Items { thread, items } | Change::Revised { thread, items } => {
                    (thread, items)
                }
                _ => continue,
            };
            let active = live.store.transcript(thread).and_then(|t| t.active_turn());
            let mut facts = vec![];
            for i in items
                .iter()
                .filter(|i| i.role == "tool" && i.detail["item"]["CommandExecution"].is_object())
            {
                let id = serde_json::to_string(&(&i.turn, &i.id)).unwrap();
                let key = (scope.clone(), thread.clone(), id);
                if active == Some(i.turn.as_str())
                    && i.detail["item"]["CommandExecution"]["exit_code"].is_null()
                {
                    self.evidence_writer.start(key, self.board_policy());
                } else if let Some(pending) = self.evidence_writer.pending.remove(&key)
                    && prior.get(thread) == Some(&i.turn)
                    && let Some(f) = pending.finish(&self.host_id.to_string(), i)
                {
                    facts.push(f);
                }
            }
            if !facts.is_empty() {
                self.evidence_writer.submit(
                    scope.clone(),
                    thread.clone(),
                    self.board_policy(),
                    facts,
                    vec![],
                );
            }
        }
        for (thread, turn) in prior {
            if live.store.transcript(thread).and_then(|t| t.active_turn()) == Some(turn.as_str()) {
                continue;
            }
            self.evidence_writer
                .pending
                .retain(|(s, t, _), _| s != scope || t != thread);
            let Some(t) = live.state.transcripts.get(thread) else {
                continue;
            };
            let claims: Vec<_> = t
                .items
                .iter()
                .filter(|i| i.role == "assistant" && i.turn == *turn)
                .map(|i| (turn.clone(), i.text.clone()))
                .collect();
            if !claims.is_empty() {
                self.evidence_writer.submit(
                    scope.clone(),
                    thread.clone(),
                    self.board_policy(),
                    vec![],
                    claims,
                );
            }
        }
    }
    pub(super) fn evidence(&self, scope: &Scope, owner: &str) -> io::Result<EvidenceBoard> {
        let tree = fingerprint(&scope.project, &self.board_policy())?;
        let state = self
            .running
            .get(scope)
            .map(|l| &l.state)
            .or_else(|| self.cold.get(scope));
        update_board(&self.state_dir, scope, owner, &tree, |board| {
            if let Some(t) = state.and_then(|s| s.transcripts.get(owner)) {
                historical(board, &t.items, &self.host_id.to_string());
            }
        })
    }
}
fn historical(board: &mut EvidenceBoard, items: &[wire::TimelineItem], host: &str) {
    for i in items {
        if i.role == "assistant" {
            let first = board.claims.len();
            board.extract(&i.turn, &i.text, 0);
            for claim in &mut board.claims[first..] {
                claim.status = ClaimStatus::Stale;
                claim.matched_fact_id = None;
            }
        } else if i.role == "tool"
            && let Some(mut f) = command_fact(host, i, 0)
            && !board.facts.iter().any(|old| old.id == f.id)
        {
            f.stale = true;
            f.recorded_at = 0;
            board.facts.push(f);
        }
    }
}
#[test]
fn claims_never_create_facts_and_expire_on_change() {
    let mut board = EvidenceBoard {
        extra: Default::default(),
        scope: Scope {
            project: "/workspace".into(),
            route: Runtime::Codex.route(None),
        },
        thread_id: "lead".into(),
        snapshot_fingerprint: "a".into(),
        facts: vec![],
        claims: vec![],
        updated_at: 1,
    };
    board.extract("one", "cargo test passed. exit_code=0", 1);
    assert!(board.facts.is_empty());
    assert_eq!(board.claims[0].status, ClaimStatus::Unverified);
    board.facts.push(fact(
        "host",
        "a",
        "cargo test",
        1,
        90,
        "test result: 2 passed; 1 failed",
    ));
    assert_eq!(board.facts[0].passed, Some(2));
    board.extract("two", "cargo test passed", 2);
    assert_eq!(board.claims[1].status, ClaimStatus::Contradicted);
    board.extract("three", "cargo test --workspace passed", 2);
    assert_eq!(board.claims[2].status, ClaimStatus::Unverified);
    for (turn, exit, expected) in [
        ("lying", 1, ClaimStatus::Contradicted),
        ("truth", 0, ClaimStatus::VerifiedByFact),
    ] {
        board.facts.push(fact(
            "host",
            "a",
            "cargo test test_failed_auth",
            exit,
            1,
            "",
        ));
        board.extract(turn, "cargo test test_failed_auth passed", 2);
        assert_eq!(board.claims.last().unwrap().status, expected);
    }
    board.refresh("b");
    assert!(board.facts[0].stale);
    assert!(board.claims.iter().all(|c| c.status == ClaimStatus::Stale));
}

#[test]
fn historical_items_and_rolling_evidence_keep_provenance() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    let policy = crate::worktrees::GitDiffPolicy {
        state_dir: dir.clone(),
        ..Default::default()
    };
    let tree = fingerprint(tmp.path(), &policy).unwrap();
    let scope = Scope {
        project: tmp.path().into(),
        route: Runtime::Codex.route(None),
    };
    let item = wire::TimelineItem {
        turn: "old".into(),
        id: "cmd".into(),
        role: "tool".into(),
        text: String::new(),
        revision: 1,
        detail: json!({"item":{"CommandExecution":{"command":"cargo test","exit_code":0}}}),
    };
    let reply = wire::TimelineItem {
        role: "assistant".into(),
        text: "cargo test passed".into(),
        ..item.clone()
    };
    let board = update_board(&dir, &scope, "lead", &tree, |b| {
        historical(b, &[item, reply], "local")
    })
    .unwrap();
    let again = update_board(&dir, &scope, "lead", &tree, |_| {}).unwrap();
    assert!(again.updated_at > board.updated_at);
    assert!(again.facts[0].stale);
    assert_eq!(again.claims[0].status, ClaimStatus::Stale);
    std::fs::write(tmp.path().join("file"), "edit").unwrap();
    assert_ne!(tree, fingerprint(tmp.path(), &policy).unwrap());
    let mut current = json!({"facts":[{"id":"a"}],"board":{"facts":[{"id":"x"}]}});
    absorb(
        &mut current,
        &json!({"facts":[{"id":"b"},{"id":"a"}],"board":{"facts":[{"id":"y"}]}}),
    );
    assert_eq!(current["facts"].as_array().unwrap().len(), 2);
    assert_eq!(current["board"]["facts"].as_array().unwrap().len(), 2);
}

#[test]
fn rolling_evidence_preserves_future_fields_through_refresh_and_replacement() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("primary");
    let other = tmp.path().join("secondary");
    let scope = Scope {
        project: tmp.path().join("project"),
        route: Runtime::Codex.route(None),
    };
    std::fs::create_dir(&scope.project).unwrap();
    let key = serde_json::to_string(&(&scope, "lead")).unwrap();
    let result = fact("host", "old", "cargo test", 0, 10, "");
    let board = update_board(&dir, &scope, "lead", "old", |b| {
        b.facts.push(result.clone());
        b.extract("turn", "cargo test passed", 1);
    })
    .unwrap();
    // The older row carries extensions missing from the more recent copy.
    let mut seed = json!(board);
    seed["future_board"] = json!({"nested":[null, true]});
    seed["facts"][0]["future_fact"] = json!(["a", 2]);
    seed["claims"][0]["future_claim"] = json!({"confidence":0.5});
    review_guide::update(&other.join(FILE), |rows| {
        rows.insert(key.clone(), json!({"updated":0,"board":seed}));
    })
    .unwrap();
    review_guide::absorb_files(&dir, &other, &[FILE]).unwrap();
    let refreshed = update_board(&dir, &scope, "lead", "changed", |_| {}).unwrap();
    assert!(refreshed.facts[0].stale);
    assert_eq!(refreshed.claims[0].status, ClaimStatus::Stale);
    let mut writer = Writer::default();
    writer.submit(
        scope,
        "lead".into(),
        crate::worktrees::GitDiffPolicy {
            state_dir: dir.clone(),
            ..Default::default()
        },
        vec![result],
        vec![
            ("turn".into(), "Running tests".into()),
            ("turn".into(), "cargo test passed".into()),
        ],
    );
    writer.shutdown();
    let rows = review_guide::read_records(&dir.join(FILE)).unwrap();
    let saved = &rows[&key]["board"];
    assert_eq!(saved["claims"][0]["status"], "unverified");
    for path in [
        "/future_board",
        "/facts/0/future_fact",
        "/claims/0/future_claim",
    ] {
        assert_eq!(saved.pointer(path), seed.pointer(path));
    }
}

#[test]
fn engine_drop_flushes_execution_snapshot_even_after_a_checkout_edit() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    ox_host_service::private_directory(&dir).unwrap();
    let config = RuntimeConfig {
        ox: "/usr/bin/false".into(),
        path: "/bin".into(),
        desktop: dir.clone(),
        home: None,
        codex_home: None,
        stock_clients: None,
    };
    let (tx, _rx) = mpsc::sync_channel(8);
    let mut engine = Engine::open(config, &dir, tx).unwrap();
    let scope = Scope {
        project: tmp.path().join("project"),
        route: Runtime::Codex.route(None),
    };
    std::fs::create_dir(&scope.project).unwrap();
    let file = scope.project.join("source");
    std::fs::write(&file, "original").unwrap();
    let policy = engine.board_policy();
    let before = fingerprint(&scope.project, &policy).unwrap();
    let item = wire::TimelineItem {
        turn: "turn".into(),
        id: "cmd".into(),
        role: "tool".into(),
        text: String::new(),
        revision: 1,
        detail: json!({"item":{"CommandExecution":{"command":"cargo test","exit_code":0}}}),
    };
    let writer = &mut engine.evidence_writer;
    let key = (scope.clone(), "lead".into(), item.id.clone());
    writer.start(key.clone(), policy.clone());
    // A FIFO barrier ensures the snapshot finished during execution.
    let (tx, rx) = mpsc::channel();
    writer.enqueue(move || tx.send(()).unwrap());
    rx.recv().unwrap();
    let result = writer
        .pending
        .remove(&key)
        .unwrap()
        .finish("host", &item)
        .unwrap();
    assert_eq!(result.snapshot_fingerprint, before);
    assert!(!result.stale);

    // Hold the worker through a second, fast command and the edit.
    let (tx, rx) = mpsc::channel();
    writer.enqueue(move || {
        let _ = rx.recv();
    });
    writer.start(key.clone(), policy.clone());
    let fast = writer
        .pending
        .remove(&key)
        .unwrap()
        .finish(
            "host",
            &wire::TimelineItem {
                id: "fast".into(),
                ..item
            },
        )
        .unwrap();
    assert!(fast.stale);
    assert!(fast.snapshot_fingerprint.is_empty());
    writer.submit(
        scope.clone(),
        "lead".into(),
        policy.clone(),
        vec![result, fast],
        vec![],
    );
    std::fs::write(&file, "edited after completion").unwrap();
    let after = fingerprint(&scope.project, &policy).unwrap();
    assert_ne!(before, after);
    tx.send(()).unwrap();
    drop(engine);

    let rows = review_guide::read_records(&dir.join(FILE)).unwrap();
    let key = serde_json::to_string(&(&scope, "lead")).unwrap();
    let mut saved: EvidenceBoard = serde_json::from_value(rows[&key]["board"].clone()).unwrap();
    assert_eq!(saved.snapshot_fingerprint, after);
    assert_eq!(saved.facts.len(), 2);
    assert_eq!(saved.facts[0].snapshot_fingerprint, before);
    assert!(saved.facts.iter().all(|f| f.stale));
    saved.refresh(&after);
    assert!(saved.facts.iter().all(|f| f.stale));
}
