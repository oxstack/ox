use super::*;
use ox_desk_core::{review_guide::*, side_chat::*, state_file::try_update_preference_at};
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
    result: ReviewResult,
}

fn slot(key: &Key) -> String {
    serde_json::to_string(&(&key.0, &key.1)).unwrap()
}
fn path(dir: &Path, key: &Key) -> PathBuf {
    dir.join(if key.2 { CHATS } else { GUIDES })
}
type Records = BTreeMap<String, Value>;
pub(crate) fn absorb(dir: &Path, other: &Path) -> io::Result<()> {
    for name in [GUIDES, CHATS] {
        let from = other.join(name);
        if from.try_exists()? {
            let records: Records = serde_json::from_slice(&std::fs::read(from)?)?;
            try_update_preference_at(&dir.join(name), Records::new, |mut ours| {
                ours.extend(records);
                Ok((ours, ()))
            })?;
        }
    }
    Ok(())
}
fn save(dir: &Path, key: &Key, value: Option<&ReviewResult>) -> io::Result<()> {
    try_update_preference_at(&path(dir, key), Records::new, |mut records| {
        if let Some(v) = value {
            let record = records.entry(slot(key)).or_insert_with(|| json!({}));
            record["result"] = json!(v);
            record["updated"] = json!(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis()
            );
            if key.2 {
                let cap = limit("OX_SIDE_CHAT_SESSIONS", 64);
                while records.len() > cap {
                    let Some(old) = records
                        .iter()
                        .filter(|(_, r)| r["result"]["Chat"]["status"] != "Generating")
                        .min_by_key(|(_, r)| r["updated"].as_u64())
                        .map(|(k, _)| k.clone())
                    else {
                        break;
                    };
                    records.remove(&old);
                }
            }
        } else {
            records.remove(&slot(key));
        }
        Ok((records, ()))
    })
}
fn previous(dir: &Path, key: &Key) -> io::Result<Option<ReviewResult>> {
    let p = path(dir, key);
    if !p.try_exists()? {
        return Ok(None);
    }
    let records: Records = serde_json::from_slice(&std::fs::read(p)?)?;
    Ok(records
        .get(&slot(key))
        .map(|v| serde_json::from_value(v["result"].clone()))
        .transpose()?)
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
        let chat = action.review_capability() == Some(wire::SIDE_CHAT_CAPABILITY);
        let key = (scope.clone(), owner.clone(), chat);
        if !crate::handover::starts_work(&action) {
            let discard = matches!(action, Action::ClearSideChat(_) | Action::CloseSideChat(_));
            if discard {
                save(&self.state_dir, &key, None)?
            }
            if let Some(active) = self.reviews.get_mut(&key) {
                active.discard |= discard;
                active.cancel.store(true, Ordering::Relaxed)
            }
            return self.reply(client, Server::Ack { id });
        }
        if self.draining.is_some() || self.update_reserved() {
            return Err(io::Error::other(crate::handover::REFUSAL));
        }
        if self.reviews.contains_key(&key) {
            return Err(io::Error::other("A request is already running."));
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
        let model = model
            .clone()
            .or_else(|| {
                (route == scope.route)
                    .then(|| live.map(|l| l.store.options(Some(&owner)).model))
                    .flatten()
            })
            .filter(|m| !m.is_empty());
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
                if !r.scope.is_valid() {
                    return Err(io::Error::other("Invalid Git scope"));
                }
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
            Action::AskSideChat(_, mut r) => {
                match &mut r.anchor {
                    SideChatAnchor::Message { excerpt, .. }
                    | SideChatAnchor::GuideStep { excerpt, .. }
                    | SideChatAnchor::DiffHunk { excerpt, .. } => {
                        *excerpt = bounded(excerpt, "OX_SIDE_CHAT_ANCHOR_BYTES", 16384)
                    }
                    SideChatAnchor::General => {}
                }
                if r.question.trim().is_empty() {
                    return Err(io::Error::other("Enter a question"));
                }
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
        save(&self.state_dir, &key, Some(&result))?;
        let policy = crate::worktrees::GitDiffPolicy {
            state_dir: self.state_dir.clone(),
            codex_home: self.config.codex_home.clone(),
            allow_outside_workspace: crate::workspace_files::allow_outside_workspace(
                self.config.codex_home.as_deref(),
            ),
        };
        let config = self.config.clone();
        let host = self.host_dir.clone();
        let tx = self.tx.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let active = Active {
            cancel: cancel.clone(),
            discard: false,
        };
        let job = key.clone();
        let run = move || {
            let ask = |input: &str| {
                side_chat::infer(&config, &host, &route, model.as_deref(), input, &cancel)
            };
            match &mut result {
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
                result,
            })));
        };
        thread::Builder::new().name("ox-review".into()).spawn(run)?;
        self.reviews.insert(key, active);
        Ok(())
    }
    pub(super) fn review_done(&mut self, mut done: Completion) -> io::Result<()> {
        let Some(active) = self.reviews.remove(&done.key) else {
            return Ok(());
        };
        if active.cancel.load(Ordering::Relaxed) {
            match &mut done.result {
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
    fn private_sidecars_survive_retirement_and_clear_independently() {
        let tmp = tempfile::tempdir().unwrap();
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
