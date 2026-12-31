use super::*;
use ox_desk_core::{review_guide::*, side_chat::*};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(crate) const GUIDES: &str = "review-guides-v1.json";
pub(crate) const CHATS: &str = "side-chats-v1.json";
pub(super) type Key = (Scope, String, bool);
#[derive(Default)]
pub(super) struct Active {
    cancel: Arc<AtomicBool>,
    discard: bool,
}
pub(crate) struct Completion {
    client: u64,
    id: String,
    key: Key,
    generation: uuid::Uuid,
    result: ReviewResult,
}

fn slot(key: &Key) -> String {
    serde_json::to_string(&(&key.0, &key.1)).unwrap()
}
fn path(dir: &Path, key: &Key) -> PathBuf {
    dir.join(if key.2 { CHATS } else { GUIDES })
}
type Records = BTreeMap<String, Value>;
const MAX_RECORD_BYTES: u64 = 128 * 1024 * 1024;

pub(crate) fn read_records(path: &Path) -> io::Result<Records> {
    use std::{fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt};
    let file = match OpenOptions::new()
        .read(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Records::new()),
        Err(e) => return Err(e),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("Expected a private review file"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_RECORD_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return Err(io::Error::other("Review file too large"));
    }
    let mut records: Records = serde_json::from_slice(&bytes)?;
    for record in records.values_mut() {
        if !record.is_object() {
            if path.ends_with(super::fleet::FILE) {
                continue;
            }
            return Err(io::Error::other("Invalid review record"));
        }
        for kind in ["Chat", "Guide"] {
            if record["result"][kind]["status"] == "Generating" {
                record["result"][kind]["status"] = json!("Failed");
                record["result"][kind]["error"] = json!("Interrupted");
            }
        }
    }
    Ok(records)
}

pub(crate) fn update(path: &Path, edit: impl FnOnce(&mut Records)) -> io::Result<()> {
    use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt};
    let dir = path.parent().unwrap();
    ox_host_service::private_directory(dir)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut records = read_records(path)?;
    edit(&mut records);
    let cap = match path.file_name().and_then(|s| s.to_str()) {
        Some(CHATS) => limit("OX_SIDE_CHAT_SESSIONS", 64),
        Some(super::fleet::FILE) => limit("OX_FLEET_RUNS_MAX", 64),
        Some(super::evidence::FILE) => limit("OX_EVIDENCE_BOARDS_MAX", 128),
        Some(crate::durable::STEPS) => usize::MAX,
        _ => limit("OX_REVIEW_GUIDE_SESSIONS", 64),
    };
    let mut expired = vec![];
    if records.len() > cap {
        // Leave future Fleet records opaque and outside this release's quota.
        let mut known = records.len();
        let fleet = path.ends_with(super::fleet::FILE);
        let mut order: Vec<_> = records
            .iter()
            .filter(|(k, v)| {
                if fleet {
                    match serde_json::from_value::<ox_desk_core::fleet::FleetRun>(v["run"].clone())
                    {
                        Ok(run) if run.id.as_str() == k.as_str() => return !run.status.active(),
                        _ => {
                            known -= 1;
                            return false;
                        }
                    }
                }
                v["active"] != true
            })
            .map(|(k, v)| (v["updated"].as_u64(), k.clone()))
            .collect();
        order.sort_unstable();
        for (_, key) in order.into_iter().take(known.saturating_sub(cap)) {
            if let Some(row) = records.remove(&key)
                && fleet
                && let Ok(run) =
                    serde_json::from_value::<ox_desk_core::fleet::FleetRun>(row["run"].clone())
            {
                expired.push(run);
            }
        }
    }
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut file, &records)?;
    if file.as_file().metadata()?.len() > MAX_RECORD_BYTES {
        return Err(io::Error::other("Review file too large"));
    }
    file.as_file().sync_all()?;
    file.persist(path)?;
    crate::durable::sync_dir(dir)?;
    drop(lock);
    for run in expired {
        super::fleet::retire_refs(&run, &Default::default());
    }
    Ok(())
}

pub(crate) fn absorb(dir: &Path, other: &Path) -> io::Result<()> {
    absorb_files(dir, other, &[GUIDES, CHATS])
}
pub(crate) fn absorb_files(dir: &Path, other: &Path, names: &[&str]) -> io::Result<()> {
    for name in names {
        let records = read_records(&other.join(name))?;
        if records.is_empty() {
            continue;
        }
        update(&dir.join(name), |ours| {
            for (key, mut incoming) in records {
                let current = ours.entry(key).or_insert_with(|| json!({}));
                if incoming["updated"].as_u64() > current["updated"].as_u64() {
                    std::mem::swap(current, &mut incoming);
                }
                if *name == super::evidence::FILE {
                    super::evidence::absorb(current, &incoming);
                }
                let (Some(incoming), Some(current)) =
                    (incoming.as_object(), current.as_object_mut())
                else {
                    continue;
                };
                for (k, v) in incoming {
                    current.entry(k).or_insert_with(|| v.clone());
                }
            }
        })?;
    }
    Ok(())
}
fn save(dir: &Path, key: &Key, value: Option<&ReviewResult>) -> io::Result<()> {
    update(&path(dir, key), |records| {
        if let Some(v) = value {
            let record = records.entry(slot(key)).or_insert_with(|| json!({}));
            record["result"] = json!(v);
            record["updated"] = json!(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis()
            );
        } else {
            records.remove(&slot(key));
        }
    })
}
fn previous(dir: &Path, key: &Key) -> io::Result<Option<ReviewResult>> {
    Ok(read_records(&path(dir, key))?
        .get(&slot(key))
        .map(|v| serde_json::from_value(v["result"].clone()))
        .transpose()?)
}

fn check_sensitivity(
    from: &ox_desk_core::runtime::Route,
    to: &ox_desk_core::runtime::Route,
    ceiling: impl Fn(&ox_desk_core::runtime::Route) -> ox_memory::Sensitivity,
) -> io::Result<()> {
    if ceiling(to) < ceiling(from) {
        return Err(io::Error::other(
            "The selected route cannot receive this conversation's sensitivity level.",
        ));
    }
    Ok(())
}

pub(super) type Jobs = HashMap<(Key, uuid::Uuid), Active>;
fn busy(jobs: &Jobs, key: &Key) -> bool {
    jobs.iter()
        .any(|((k, _), active)| k == key && !active.cancel.load(Ordering::Relaxed))
}
fn register(jobs: &mut Jobs, key: Key, generation: uuid::Uuid, active: Active) {
    // Cancelled generations retain their update blocker until they finish.
    for ((k, _), prior) in jobs.iter_mut() {
        if k == &key {
            prior.discard = true;
        }
    }
    jobs.insert((key, generation), active);
}

impl Engine {
    pub(super) fn review_action(
        &mut self,
        client: u64,
        id: String,
        scope: Scope,
        action: Action,
    ) -> io::Result<()> {
        let owner = action_thread(&action).unwrap().to_owned();
        if matches!(action, Action::Fleet(..) | Action::Evidence(_)) {
            let result = if matches!(&action,Action::Fleet(_,op) if !matches!(**op,ox_desk_core::fleet::FleetAction::List | ox_desk_core::fleet::FleetAction::Evidence{..}))
            {
                let receipt = format!("fleet:{id}");
                match self
                    .action_journal
                    .claim(&scope, &receipt, digest(&action, &None)?)?
                {
                    crate::action_journal::Admission::Accepted(_) => self.board_action(
                        client,
                        &scope,
                        &owner,
                        Action::Fleet(
                            owner.clone(),
                            Box::new(ox_desk_core::fleet::FleetAction::List),
                        ),
                    )?,
                    crate::action_journal::Admission::New => {
                        let outcome = self.board_action(client, &scope, &owner, action);
                        let reply = match &outcome {
                            Ok(_) => Server::Ack { id: receipt },
                            Err(e) => Server::Error {
                                id: Some(receipt),
                                message: e.to_string(),
                            },
                        };
                        self.action_journal.observe(&scope, &reply)?;
                        outcome?
                    }
                }
            } else {
                self.board_action(client, &scope, &owner, action)?
            };
            return self.reply(
                client,
                Server::ReviewResult {
                    id,
                    scope,
                    thread: owner,
                    result: Box::new(result),
                },
            );
        }
        let chat = action.review_capability() == Some(wire::SIDE_CHAT_CAPABILITY);
        let key = (scope.clone(), owner.clone(), chat);
        if !crate::handover::starts_work(&action) {
            let discard = matches!(action, Action::ClearSideChat(_) | Action::CloseSideChat(_));
            if discard {
                save(&self.state_dir, &key, None)?
            }
            for (_, active) in self.reviews.iter_mut().filter(|((k, _), _)| k == &key) {
                active.discard |= discard;
                active.cancel.store(true, Ordering::Relaxed)
            }
            return self.reply(client, Server::Ack { id });
        }
        if self.draining.is_some() || self.update_reserved() {
            return Err(io::Error::other(crate::handover::REFUSAL));
        }
        if busy(&self.reviews, &key) {
            return Err(io::Error::other("A request is already running."));
        }
        let routes = self.config.prepare()?.routes;
        if owner.is_empty()
            || owner.len() > 256
            || !action.valid_review_request(|r| routes.contains(r), true, true)
        {
            return Err(io::Error::other(
                "Invalid review route, model, scope or question",
            ));
        }
        let live = self.running.get(&scope);
        let parent = live
            .map(|l| &l.state)
            .or_else(|| self.cold.get(&scope))
            .ok_or_else(|| io::Error::other("Open the parent conversation first."))?;
        if !parent.sessions.iter().any(|s| s.id == owner)
            && !parent.transcripts.contains_key(&owner)
        {
            return Err(io::Error::other("Unknown parent conversation"));
        }
        let (route, model) = match &action {
            Action::GenerateReviewGuide(_, r) => (&r.route, &r.model),
            Action::AskSideChat(_, r) => (&r.route, &r.model),
            _ => unreachable!(),
        };
        let route = route.clone().unwrap_or_else(|| {
            live.map_or_else(
                || scope.route.clone(),
                |l| l.store.thread_route(Some(&owner)),
            )
        });
        if !routes.contains(&route) || !valid_route(&route, true) {
            return Err(io::Error::other("Select a configured review route"));
        }
        check_sensitivity(
            &scope.route,
            &route,
            ox_desk_core::memory::route_sensitivity_ceiling,
        )?;
        let mut model = model
            .clone()
            .or_else(|| {
                let store = &live?.store;
                (route == store.thread_route(Some(&owner)))
                    .then(|| store.options(Some(&owner)).model)
            })
            .filter(|m| !m.is_empty());
        if route.runtime == Runtime::Codex {
            if let ox_desk_core::runtime::Billing::Api(alias) = &route.billing {
                model = Some(alias.clone());
            } else if model.as_deref().is_none_or(|m| m == "default")
                && let Some(live) = live
                && live.store.thread_route(Some(&owner)) == route
                && let Some((slug, info)) = live
                    .store
                    .command_caps(Some(&owner))
                    .models
                    .iter()
                    .find(|(_, info)| info.is_default)
            {
                model = Some(info.resolved.as_ref().unwrap_or(slug).clone());
            }
        }
        if model.as_deref().is_some_and(|m| !valid_model(m)) {
            return Err(io::Error::other("Invalid review model"));
        }
        let mut prompt = String::new();
        let mut targets = vec![];
        let recorded = if let Action::GenerateReviewGuide(_, r) = &action
            && r.recorded_turn
        {
            let wire::GitDiffScope::Checkpoint { turn } = &r.scope else {
                return Err(io::Error::other("Missing turn"));
            };
            Some(
                live.and_then(|l| l.store.transcript(&owner))
                    .and_then(|t| t.reviews.get(turn))
                    .map(|review| recorded_view(review, &scope.project))
                    .ok_or_else(|| io::Error::other("Load the recorded turn first"))?,
            )
        } else {
            None
        };
        let mut result = match action {
            Action::GenerateReviewGuide(_, mut r) => {
                if matches!(r.scope, wire::GitDiffScope::WorkerResult { .. }) {
                    targets = self.worker_diff_targets(&scope, Some(&owner))
                }
                r.route = Some(route.clone());
                r.model = model.clone();
                ReviewResult::Guide(ReviewGuide {
                    id: uuid::Uuid::new_v4().to_string(),
                    request: *r,
                    snapshot_fingerprint: String::new(),
                    status: ReviewGuideStatus::Generating,
                    stale: false,
                    steps: vec![],
                    error: None,
                })
            }
            Action::AskSideChat(_, r) => {
                let mut session = match previous(&self.state_dir, &key)? {
                    Some(ReviewResult::Chat(s))
                        if r.session_id.as_ref() == Some(&s.id) && s.anchor == r.anchor =>
                    {
                        s
                    }
                    _ => SideChatSession {
                        id: uuid::Uuid::new_v4().to_string(),
                        anchor: r.anchor,
                        status: SideChatStatus::Ready,
                        messages: vec![],
                        error: None,
                    },
                };
                session.status = SideChatStatus::Generating;
                session.error = None;
                session.messages.push(SideChatMessage {
                    assistant: false,
                    route: route.clone(),
                    model: model.clone(),
                    text: bounded(&r.question, "OX_SIDE_CHAT_MESSAGE_BYTES", 32768),
                });
                side_chat::trim(&mut session);
                prompt = side_chat::prompt(&session, parent.transcripts.get(&owner));
                ReviewResult::Chat(session)
            }
            _ => unreachable!(),
        };
        let generation = uuid::Uuid::new_v4();
        let policy = crate::worktrees::GitDiffPolicy {
            state_dir: self.state_dir.clone(),
            codex_home: self.config.codex_home.clone(),
            allow_outside_workspace: crate::workspace_files::allow_outside_workspace(
                self.config.codex_home.as_deref(),
            ),
        };
        let config = self.config.clone();

        let tx = self.tx.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let active = Active {
            cancel: cancel.clone(),
            discard: false,
        };
        let job = key.clone();
        let run = move || {
            let ask =
                |input: &str| side_chat::infer(&config, &route, model.as_deref(), input, &cancel);
            match &mut result {
                ReviewResult::Fleet(..) | ReviewResult::Evidence(_) => unreachable!(),
                ReviewResult::Chat(s) => match ask(&prompt) {
                    Ok(answer) => {
                        s.messages.push(SideChatMessage {
                            assistant: true,
                            route,
                            model,
                            text: bounded(&answer, "OX_SIDE_CHAT_MESSAGE_BYTES", 32768),
                        });
                        side_chat::trim(s);
                        s.status = SideChatStatus::Ready
                    }
                    Err(e) => {
                        s.status = SideChatStatus::Failed;
                        s.error = Some(e.to_string())
                    }
                },
                ReviewResult::Guide(g) => {
                    let read = |request: &wire::GitDiffScope| match request {
                        _ if recorded.is_some() => recorded.clone().unwrap(),
                        wire::GitDiffScope::Checkpoint { turn } => {
                            crate::worktrees::checkpoints::inspect(&scope, &owner, turn, &policy)
                        }
                        _ => crate::worktrees::read_git_diff(
                            &scope.project,
                            request,
                            targets.clone(),
                            &policy,
                        ),
                    };
                    let view = read(&g.request.scope);
                    g.snapshot_fingerprint = snapshot_fingerprint(&g.request.scope, &view);
                    let steps = (|| {
                        if let Some(e) = &view.error {
                            return Err(e.clone());
                        }
                        if view.files.is_empty() {
                            return Err("No changes in this scope.".into());
                        }
                        let diff = bounded(
                            &serde_json::to_string(&view.files).unwrap(),
                            "OX_REVIEW_GUIDE_DIFF_BYTES",
                            131072,
                        );
                        let prompt = format!(
                            "Guide me through these changes in conceptual order. \
 Return only a JSON array. Each object has title, explanation, file (exact relative path), \
 line_start and line_end (numbers), hunk_header (exact @@ line), optional risk object \
 with level Low, Medium or High and concise note. Diff data: {diff}"
                        );
                        let text = ask(&prompt).map_err(|e| e.to_string())?;
                        let mut steps = parse_review_guide_output(&text)?;
                        for step in &mut steps {
                            let Some(file) = view.files.iter().find(|file| file.path == step.file)
                            else {
                                return Err("The model named a file outside this diff.".into());
                            };
                            if let Some(header) = file
                                .diff
                                .lines()
                                .nth(step.offset(&file.diff))
                                .filter(|h| h.starts_with("@@"))
                            {
                                step.hunk_header = header.to_owned()
                            }
                        }
                        Ok(steps)
                    })();
                    match steps {
                        Ok(steps) => {
                            g.steps = steps;
                            g.status = ReviewGuideStatus::Ready;
                            g.stale =
                                snapshot_fingerprint(&g.request.scope, &read(&g.request.scope))
                                    != g.snapshot_fingerprint
                        }
                        Err(e) => {
                            g.status = ReviewGuideStatus::Failed;
                            g.error = Some(e)
                        }
                    }
                }
            }
            let _ = tx.send(Message::ReviewDone(Box::new(Completion {
                client,
                id,
                key: job,
                generation,
                result,
            })));
        };
        thread::Builder::new().name("ox-review".into()).spawn(run)?;
        register(&mut self.reviews, key, generation, active);
        Ok(())
    }
    pub(super) fn review_done(&mut self, mut done: Completion) -> io::Result<()> {
        let Some(active) = self.reviews.remove(&(done.key.clone(), done.generation)) else {
            return Ok(());
        };
        if active.cancel.load(Ordering::Relaxed) {
            match &mut done.result {
                ReviewResult::Fleet(..) | ReviewResult::Evidence(_) => unreachable!(),
                ReviewResult::Chat(s) => {
                    s.status = SideChatStatus::Cancelled;
                    s.error = None
                }
                ReviewResult::Guide(g) => {
                    g.status = ReviewGuideStatus::Cancelled;
                    g.error = None
                }
            }
        }
        if !active.discard
            && let Err(e) = save(&self.state_dir, &done.key, Some(&done.result))
        {
            return self.reply(
                done.client,
                Server::Error {
                    id: Some(done.id),
                    message: e.to_string(),
                },
            );
        }
        self.reply(
            done.client,
            Server::ReviewResult {
                id: done.id,
                scope: done.key.0,
                thread: done.key.1,
                result: Box::new(done.result),
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn cancelled_generation_drains_without_blocking_or_overwriting_retry() {
        for side in [true, false] {
            let key = (
                Scope {
                    project: "/tmp".into(),
                    route: Runtime::Codex.route(None),
                },
                "lead".into(),
                side,
            );
            let mut jobs = Jobs::new();
            let old = uuid::Uuid::new_v4();
            let new = uuid::Uuid::new_v4();
            register(&mut jobs, key.clone(), old, Active::default());
            assert!(busy(&jobs, &key));
            jobs[&(key.clone(), old)]
                .cancel
                .store(true, Ordering::Relaxed);
            assert!(!busy(&jobs, &key));
            register(&mut jobs, key.clone(), new, Active::default());
            assert_eq!(jobs.len(), 2);
            assert!(jobs.remove(&(key.clone(), old)).unwrap().discard);
            assert!(busy(&jobs, &key));
            assert!(!jobs[&(key, new)].discard);
        }
    }
    #[test]
    fn local_only_context_cannot_move_to_google() {
        use ox_memory::Sensitivity::{LocalOnly, Private};
        let parent = Runtime::Codex.route(None);
        let google = Runtime::Antigravity.route(None);
        let ceiling = |r: &ox_desk_core::runtime::Route| {
            if r.runtime == Runtime::Antigravity {
                Private
            } else {
                LocalOnly
            }
        };
        assert!(check_sensitivity(&parent, &google, ceiling).is_err());
        assert!(check_sensitivity(&google, &parent, ceiling).is_ok());
    }
    #[test]
    fn rolling_merge_keeps_newer_primary_ties_and_unknown_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let primary = root.join("primary");
        let secondary = root.join("second");
        let extra = [
            crate::engine::fleet::FILE,
            crate::engine::evidence::FILE,
            crate::durable::STEPS,
        ];
        for name in [GUIDES, CHATS].into_iter().chain(extra) {
            for (dir, time, field) in [(&primary, 3, "new"), (&secondary, 2, "old")] {
                update(&dir.join(name), |records| {
                    records.insert(
                        "one".into(),
                        json!({"updated":time,"result":field,field:true}),
                    );
                    records.insert("tie".into(), json!({"updated":1,"result":field}));
                    records.insert("other".into(), json!({"updated":5-time,"result":field}));
                })
                .unwrap();
            }
            absorb(&primary, &secondary).unwrap();
            absorb_files(&primary, &secondary, &extra).unwrap();
            let rows = read_records(&primary.join(name)).unwrap();
            assert_eq!(
                rows["one"],
                json!({"updated":3,"result":"new","new":true,"old":true})
            );
            assert_eq!(rows["tie"]["result"], "new");
            assert_eq!(rows["other"]["result"], "old");
        }
    }
    #[test]
    fn rolling_merge_trims_both_sidecars_after_combining() {
        let tmp = tempfile::tempdir().unwrap();
        let primary = tmp.path().join("primary");
        let secondary = tmp.path().join("secondary");
        for name in [GUIDES, CHATS] {
            for (dir, start) in [(&primary, 0), (&secondary, 40)] {
                update(&dir.join(name), |rows| {
                    for i in start..start + 40 {
                        rows.insert(i.to_string(), json!({"updated":i}));
                    }
                })
                .unwrap();
            }
            absorb(&primary, &secondary).unwrap();
            let rows = read_records(&primary.join(name)).unwrap();
            let cap = limit(
                if name == CHATS {
                    "OX_SIDE_CHAT_SESSIONS"
                } else {
                    "OX_REVIEW_GUIDE_SESSIONS"
                },
                64,
            );
            assert_eq!(rows.len(), 80.min(cap));
            assert!(rows.contains_key("79"));
        }
    }
    #[test]
    fn private_sidecars_reject_symlinks_and_retire_interrupted_records() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("state").join(CHATS);
        update(&p, |records| {
            records.insert(
                "one".into(),
                json!({"result":{"Chat":{"status":"Generating"}}}),
            );
        })
        .unwrap();
        assert_eq!(
            read_records(&p).unwrap()["one"]["result"]["Chat"]["status"],
            "Failed"
        );
        let other = p.with_file_name(GUIDES);
        std::os::unix::fs::symlink(&p, &other).unwrap();
        assert!(read_records(&other).is_err());
        std::os::unix::fs::symlink(&p, other.with_extension("lock")).unwrap();
        assert!(update(&other, |_| {}).is_err());
    }
    #[test]
    fn private_sidecars_survive_retirement_and_clear_independently() {
        let tmp = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let other = root.join("other");
        let scope = Scope {
            project: root.clone(),
            route: Runtime::Codex.route(None),
        };
        let key = (scope.clone(), "lead".into(), true);
        let chat = ReviewResult::Chat(SideChatSession {
            id: "one".into(),
            anchor: SideChatAnchor::General,
            status: SideChatStatus::Ready,
            messages: vec![],
            error: None,
        });
        save(&other, &key, Some(&chat)).unwrap();
        let guide_key = (scope, "lead".into(), false);
        let guide = ReviewResult::Guide(ReviewGuide {
            id: "guide".into(),
            request: ReviewGuideRequest {
                recorded_turn: false,
                scope: wire::GitDiffScope::Uncommitted,
                route: None,
                model: None,
            },
            snapshot_fingerprint: "old".into(),
            stale: false,
            status: ReviewGuideStatus::Ready,
            steps: vec![],
            error: None,
        });
        save(&root, &guide_key, Some(&guide)).unwrap();
        for _ in 0..2 {
            absorb(&root, &other).unwrap();
        }
        for file in [GUIDES, CHATS] {
            assert_eq!(
                std::fs::metadata(root.join(file))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            )
        }
        assert_eq!(previous(&root, &key).unwrap(), Some(chat));
        save(&root, &key, None).unwrap();
        assert_eq!(previous(&root, &key).unwrap(), None);
        assert_eq!(previous(&root, &guide_key).unwrap(), Some(guide));
        for name in ["ownership-v1.json", "unconfirmed-sends-v1.json"] {
            assert!(!root.join(name).exists())
        }
    }
}
