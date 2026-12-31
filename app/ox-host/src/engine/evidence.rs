//! Only process exit records and typed runtime command completions create facts.
use super::*;
use ox_desk_core::evidence::*;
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
pub(super) fn absorb(current: &mut Value, incoming: &Value) {
    for path in ["/facts", "/board/facts", "/board/claims"] {
        let Some(other) = incoming.pointer(path).and_then(Value::as_array) else {
            continue;
        };
        let Some(list) = current.pointer_mut(path).and_then(Value::as_array_mut) else {
            continue;
        };
        let mut ids: std::collections::HashSet<_> = list.iter().map(|v| v["id"].clone()).collect();
        for item in other {
            if ids.insert(item["id"].clone()) {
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

#[derive(Default)]
pub(super) struct Writer {
    queue: Option<std::sync::mpsc::Sender<Batch>>,
    pending: HashMap<(Scope, String, String), Instant>,
}
struct Batch {
    scope: Scope,
    owner: String,
    policy: crate::worktrees::GitDiffPolicy,
    facts: Vec<EvidenceFact>,
    claims: Vec<(String, String)>,
}
impl Writer {
    fn submit(&mut self, batch: Batch) {
        let queue = self.queue.get_or_insert_with(|| {
            let (tx, rx) = std::sync::mpsc::channel::<Batch>();
            std::thread::spawn(move || {
                for mut job in rx {
                    let Ok(tree) = fingerprint(&job.scope.project, &job.policy) else {
                        continue;
                    };
                    let _ = update_board(
                        &job.policy.state_dir,
                        &job.scope,
                        &job.owner,
                        &tree,
                        |board| {
                            for mut f in job.facts.drain(..) {
                                f.snapshot_fingerprint.clone_from(&tree);
                                board.facts.retain(|old| old.id != f.id);
                                board.facts.push(f);
                            }
                            for (turn, text) in job.claims {
                                board.claims.retain(|c| {
                                    c.source_turn_id != turn || c.status != ClaimStatus::Stale
                                });
                                board.extract(&turn, &text, fleet::now());
                            }
                        },
                    );
                }
            });
            tx
        });
        let _ = queue.send(batch);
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
                    self.evidence_writer
                        .pending
                        .entry(key)
                        .or_insert_with(Instant::now);
                } else if let Some(start) = self.evidence_writer.pending.remove(&key)
                    && prior.get(thread) == Some(&i.turn)
                    && let Some(f) = command_fact(
                        &self.host_id.to_string(),
                        i,
                        start.elapsed().as_millis() as u64,
                    )
                {
                    facts.push(f);
                }
            }
            if !facts.is_empty() {
                self.evidence_writer.submit(Batch {
                    scope: scope.clone(),
                    owner: thread.clone(),
                    policy: self.board_policy(),
                    facts,
                    claims: vec![],
                });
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
                self.evidence_writer.submit(Batch {
                    scope: scope.clone(),
                    owner: thread.clone(),
                    policy: self.board_policy(),
                    facts: vec![],
                    claims,
                });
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
