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
        let fingerprint = fleet::fingerprint(root, &policy).ok()?;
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
            row["updated"] = fleet::now().into();
            if let Some(list) = row["facts"].as_array_mut() {
                list.push(json!(fact))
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
impl Engine {
    pub(super) fn observe_evidence(&self, scope: &Scope, changes: &[Change]) {
        for change in changes {
            let (thread, items) = match change {
                Change::Items { thread, items } | Change::Revised { thread, items } => {
                    (thread, items)
                }
                Change::Notification { thread, .. } => {
                    let _ = self.evidence(scope, thread);
                    continue;
                }
                _ => continue,
            };
            for i in items.iter().filter(|i| i.role == "tool") {
                let command = &i.detail["item"]["CommandExecution"];
                let (Some(cmd), Some(exit)) = (
                    command["command"].as_str(),
                    command["exit_code"]
                        .as_i64()
                        .and_then(|n| i32::try_from(n).ok()),
                ) else {
                    continue;
                };
                if let Ok(mut board) = self.load_board(scope, thread) {
                    let id = serde_json::to_string(&(&i.turn, &i.id)).unwrap();
                    if board.facts.iter().any(|f| f.id == id) {
                        continue;
                    }
                    let mut f = fact(
                        &self.host_id.to_string(),
                        &board.snapshot_fingerprint,
                        cmd,
                        exit,
                        command["duration_ms"].as_u64().unwrap_or_default(),
                        command["aggregated_output"].as_str().unwrap_or_default(),
                    );
                    f.id = id;
                    board.facts.push(f);
                    let _ = self.save_board(&mut board);
                }
            }
        }
    }
    fn load_board(&self, scope: &Scope, owner: &str) -> io::Result<EvidenceBoard> {
        let snapshot_fingerprint = fleet::fingerprint(&scope.project, &self.board_policy())?;
        let records = review_guide::read_records(&self.state_dir.join(FILE))?;
        let key = serde_json::to_string(&(scope, owner))?;
        let mut board: EvidenceBoard = match records.get(&key) {
            Some(row) => serde_json::from_value(row["board"].clone())?,
            None => EvidenceBoard {
                scope: scope.clone(),
                thread_id: owner.into(),
                snapshot_fingerprint: snapshot_fingerprint.clone(),
                facts: vec![],
                claims: vec![],
                updated_at: 0,
            },
        };
        if let Some(row) = records.get(&format!("workspace:{}", scope.project.display())) {
            for f in serde_json::from_value::<Vec<EvidenceFact>>(row["facts"].clone())? {
                if !board.facts.iter().any(|old| old.id == f.id) {
                    board.facts.push(f)
                }
            }
        }
        board.refresh(&snapshot_fingerprint);
        Ok(board)
    }
    fn save_board(&self, board: &mut EvidenceBoard) -> io::Result<()> {
        board.updated_at = fleet::now();
        let key = serde_json::to_string(&(&board.scope, &board.thread_id))?;
        review_guide::update(&self.state_dir.join(FILE), |rows| {
            let row = rows.entry(key).or_insert_with(|| json!({}));
            row["updated"] = board.updated_at.into();
            row["board"] = json!(board);
        })
    }
    pub(super) fn evidence(&self, scope: &Scope, owner: &str) -> io::Result<EvidenceBoard> {
        let mut board = self.load_board(scope, owner)?;
        let state = self
            .running
            .get(scope)
            .map(|l| &l.state)
            .or_else(|| self.cold.get(scope));
        if let Some(t) = state.and_then(|s| s.transcripts.get(owner)) {
            for item in t.items.iter().filter(|i| i.role == "assistant") {
                board.extract(&item.turn, &item.text, fleet::now());
            }
        }
        self.save_board(&mut board)?;
        Ok(board)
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
    board.refresh("b");
    assert!(board.facts[0].stale);
    assert!(board.claims.iter().all(|c| c.status == ClaimStatus::Stale));
}
