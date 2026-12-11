//! A Claude Code session that a stock client is driving outside OX. OX reads its journal
//! read-only, refreshes it while it is open, and never resumes it, so the two clients do
//! not write the same transcript. The user can fork it into a new OX session instead.
use super::*;
use crate::claude::live;
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant, SystemTime},
};

pub(super) const HINT: &str = "This conversation is running in Claude Code right now. OX shows it read-only so the two don't collide. When it's closed there, you can continue it here.";
const EVERY: Duration = Duration::from_secs(4);

#[derive(Default)]
pub(super) struct Native {
    live: HashSet<String>,
    /// Sessions OX has driven in this run: their journal age says nothing about a
    /// foreign client, so only a foreign process names them.
    /// The journal's modification time when OX took the session over.
    pub(super) ox_seen: HashMap<String, Option<SystemTime>>,
    next: Option<Instant>,
}
#[derive(Default)]
pub(super) struct Viewer {
    /// The session was closed when selected; release the viewer after the first read.
    snapshot_only: bool,
    confirm_alias: bool,
    loaded: Option<SystemTime>,
    /// Drain child-only appends once after the native owner disappears.
    checked_after_exit: bool,
    last_child_write: Option<SystemTime>,
    pub(super) loading: bool,
    /// Where the last read stopped; `None` until the first full read finishes (or after
    /// a failure), so the next tick reads from the start.
    follower: Option<Box<history::Follower>>,
    /// Lazily opened children waiting to attach to `follower` once its background tick returns.
    pending_children: Vec<history::AttachedChild>,
    /// Pending `Agent`/`Task` tools waiting for `.meta.json` sidecar discovery.
    pending_tools: Vec<(String, Option<String>)>,
}

impl Viewer {
    pub(super) fn watch_child(&mut self, child: history::AttachedChild) {
        if let Some(follower) = self.follower.as_mut() {
            follower.attach_child(child);
        } else {
            self.pending_children.push(child);
        }
    }

    pub(super) fn watch_pending(&mut self, tool: String, parent_tool: Option<String>) {
        if let Some(follower) = self.follower.as_mut() {
            follower.watch_pending(tool, parent_tool);
        } else {
            self.pending_tools.push((tool, parent_tool));
        }
    }
}

impl Store {
    /// A stock client is running this session right now. A remote client reads the
    /// host's `native_live` capability.
    pub fn is_native_live(&self, id: &str) -> bool {
        if let Some(remote) = self.remote() {
            return remote.can(id, "native_live");
        }
        if self.is_session_scoped() {
            return self.claude().native.live.contains(id);
        }
        self.transcripts.get(id).is_some_and(|t| t.native_live)
    }
    /// The stock client that has the session open outside OX.
    pub fn native_app(&self) -> &'static str {
        self.profile.route.runtime.name()
    }
    pub fn native_live_hint(&self) -> String {
        HINT.replace("Claude Code", self.native_app())
    }
    /// The next refresh while a native session is open, so an idle host wakes for it.
    pub(in crate::store) fn native_deadline(&self) -> Option<Instant> {
        if self.remote().is_some() {
            return None;
        }
        if !self.is_session_scoped() {
            // While a read is outstanding the probe cannot run, so its deadline is not
            // re-armed: an overdue timer would spin the host loop until the reply lands.
            return self
                .selected
                .as_ref()
                .filter(|id| !self.native_request_outstanding(id))
                .and_then(|id| self.transcripts.get(id))
                .filter(|t| t.native_live)
                .and_then(|t| t.native_next);
        }
        let p = self.claude();
        p.sessions
            .values()
            .any(|s| s.viewer.is_some())
            .then(|| p.native.next.unwrap_or_else(Instant::now))
    }
    pub(in crate::store) fn native_live_now(&mut self, id: &str) -> bool {
        self.refresh_native(Instant::now(), true);
        self.claude().native.live.contains(id)
    }

    /// One stat per saved session and at most one /proc scan.
    fn scan_native(&self) -> HashSet<String> {
        let p = self.claude();
        let origin = if self.profile.route.is_api() {
            Origin::Api
        } else {
            Origin::Subscription
        };
        let mut processes = live::ids_in_processes();
        // A terminal client registers itself; that holds while it is quiet for minutes.
        let listed = live::ids_in_registry(match origin {
            Origin::Api => &p.launcher.profiles.api,
            _ => &p.launcher.profiles.subscription,
        });
        processes.extend(listed.ids);
        // Current Claude Code keeps a registry of its live clients. When it exists it is
        // authoritative: a journal written moments ago (a fixture, a terminal client that
        // just closed) says nothing without a live registered pid. Only an older Claude
        // Code, with no registry, falls back to the journal's age.
        // When a pid's liveness cannot be determined (no procfs, odd errno) the registry is
        // not authoritative and the journal's age still counts.
        let registry = listed.authoritative;
        let now = SystemTime::now();
        let mut found = HashSet::new();
        for key in p.catalog.keys().filter(|k| !k.contains('/')) {
            // OX's own process for it is not a foreign one.
            if p.sessions.get(key).is_some_and(|s| s.viewer.is_none()) {
                continue;
            }
            let Ok(raw) = stock_id(key) else { continue };
            if processes.contains(raw) {
                found.insert(key.clone());
                continue;
            }
            // When the client's process registry is authoritative, journal age
            // is never consulted, so skip per-session `stat()` calls entirely.
            if registry {
                continue;
            }
            // A recent write means "someone else" when the journal's last row came from a
            // client other than OX's headless one. OX's own earlier runs (before an
            // upgrade) left `sdk-cli` on the last row. A session OX drove in this run is
            // only masked until the journal moves past what OX found: a stock
            // `claude --continue` has no session id on its command line, so a fresh
            // `cli` row after OX let go is what names it.
            let profiles = &p.launcher.profiles;
            let modified = profiles.modified(&self.profile.project, raw, origin).ok();
            let moved_since_ox = match p.native.ox_seen.get(key) {
                Some(Some(baseline)) => modified.is_some_and(|m| m > *baseline),
                Some(None) | None => true,
            };
            // Older clients have no process registry. While viewing their journal, use
            // the same freshness window for independent child writes as for the parent.
            let child_write = p
                .sessions
                .get(key)
                .and_then(|s| s.viewer.as_ref())
                .and_then(|v| v.last_child_write);
            let fresh = moved_since_ox
                && (modified.is_some_and(|m| live::is_fresh(m, now))
                    || child_write.is_some_and(|m| live::is_fresh(m, now)))
                && profiles
                    .last_entrypoint(&self.profile.project, raw, origin)
                    .as_deref()
                    != Some(live::HEADLESS_ENTRYPOINT);
            if fresh {
                found.insert(key.clone());
            }
        }
        found
    }

    pub(in crate::store) fn refresh_native(&mut self, now: Instant, force: bool) {
        if self.remote().is_some() {
            return;
        }
        if !self.is_session_scoped() {
            self.refresh_native_codex(now);
            return;
        }
        if !force && self.claude().native.next.is_some_and(|at| now < at) {
            return;
        }
        let found = self.scan_native();
        let p = self.claude_mut();
        p.native.next = Some(now + EVERY);
        let changed = p.native.live != found;
        p.native.live = found;
        let viewers: Vec<String> = p
            .sessions
            .iter()
            .filter(|(_, s)| s.viewer.is_some())
            .map(|(k, _)| k.clone())
            .collect();
        for id in viewers {
            self.follow_native(&id);
        }
        // A viewer that was let go while the other client was quiet comes back when its
        // journal is live again, so the open transcript keeps following.
        if let Some(id) = self.selected.clone()
            && !id.contains('/')
            && self.claude().native.live.contains(&id)
            && !self.claude().sessions.contains_key(&id)
        {
            let _ = self.view_native(&id);
        }
        if changed {
            self.changed.mark(Changed::THREADS);
        }
    }

    /// Re-read a viewed journal that moved; leave it once the other client is gone.
    fn follow_native(&mut self, id: &str) {
        let origin = if self.profile.route.is_api() {
            Origin::Api
        } else {
            Origin::Subscription
        };
        let Ok(raw) = stock_id(id) else { return };
        let modified = self
            .claude()
            .launcher
            .profiles
            .modified(&self.profile.project, raw, origin)
            .ok();
        let Some(viewer) = self
            .claude()
            .sessions
            .get(id)
            .and_then(|s| s.viewer.as_ref())
        else {
            return;
        };
        if viewer.loading {
            return;
        }
        let moved = modified != viewer.loaded;
        let live = self.claude().native.live.contains(id);
        let check_children = viewer
            .follower
            .as_ref()
            .is_some_and(|f| f.watches_children())
            && (live || !viewer.checked_after_exit);
        if moved {
            // The row's age follows the journal.
            if let Some(secs) = modified
                .and_then(|m| m.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
            {
                if let Some(row) = self.claude_mut().catalog.get_mut(id) {
                    row.updated_at = row.updated_at.max(secs);
                }
                if let Some(row) = self.catalog.get_mut(id) {
                    row.updated_at = row.updated_at.max(secs);
                }
                self.catalog_revision += 1;
                self.changed.mark(Changed::THREADS);
            }
        }
        if moved || check_children {
            self.start_view_load(id);
        } else if !live {
            self.leave_native(id);
        }
    }

    /// Read history from disk. Keep following only while stock owns the journal.
    pub(super) fn view_native(&mut self, id: &str) -> io::Result<()> {
        self.view_journal(id, false)
    }

    pub(super) fn view_journal(&mut self, id: &str, confirm_alias: bool) -> io::Result<()> {
        if self.claude().sessions.contains_key(id) {
            return Ok(());
        }
        let snapshot_only = !self.is_native_live(id);
        if snapshot_only {
            if let Billing::Api(alias) = &self.profile.route.billing
                && !self.resume_models.contains_key(id)
            {
                let launcher = &self.claude().launcher;
                if let Some(model) = Bindings::new(launcher.index.clone()).selected_model(
                    &self.profile.project,
                    &launcher.profiles.api,
                    stock_id(id)?,
                    alias,
                )? {
                    self.resume_models.insert(id.into(), model);
                }
            }
            self.ended_threads.insert(id.into());
        }
        let p = self.claude_mut();
        p.serial += 1;
        let generation = p.serial;
        p.sessions.insert(
            id.to_owned(),
            Process {
                generation,
                viewer: Some(Viewer {
                    snapshot_only,
                    confirm_alias,
                    ..Viewer::default()
                }),
                ..Default::default()
            },
        );
        let t = self.transcripts.entry(id.into()).or_default();
        t.loading = true;
        t.error = None;
        self.start_view_load(id);
        self.changed.transcript(id);
        self.changed.mark(Changed::THREADS);
        Ok(())
    }

    fn start_view_load(&mut self, id: &str) {
        let origin = if self.profile.route.is_api() {
            Origin::Api
        } else {
            Origin::Subscription
        };
        let profile = self.profile.clone();
        let Ok(raw) = stock_id(id).map(str::to_owned) else {
            return;
        };
        let p = self.claude_mut();
        let launcher = p.launcher.clone();
        let receive = p.deliver.clone();
        let Some(process) = p.sessions.get_mut(id) else {
            return;
        };
        let generation = process.generation;
        let alive = process.events.lifetime();
        let Some(viewer) = process.viewer.as_mut() else {
            return;
        };
        viewer.checked_after_exit = !p.native.live.contains(id);
        let mut follower = viewer.follower.take();
        let confirm_alias = viewer.confirm_alias;
        let watch_active = !viewer.snapshot_only;
        viewer.loading = true;
        viewer.loaded = launcher
            .profiles
            .modified(&profile.project, &raw, origin)
            .ok();
        let key = id.to_owned();
        thread::spawn(move || {
            let emit = |data| {
                receive(LinkEvent::Claude(Update {
                    owner: key.clone(),
                    generation,
                    data,
                }))
            };
            // Only the appended bytes when this viewer already holds the journal's state.
            let resumed = match follower.as_mut() {
                Some(f) => f.advance(&alive, |tail| emit(Data::Tail(tail))),
                None => Ok(false),
            };
            let loaded = match resumed {
                Ok(true) => Ok(follower),
                Ok(false) => launcher
                    .saved_session(&profile, &raw, confirm_alias)
                    .and_then(|saved| {
                        history::Follower::load(
                            &profile,
                            &key,
                            saved,
                            follower.as_deref_mut(),
                            watch_active,
                            &alive,
                            |batch| emit(Data::History(batch)),
                        )
                    })
                    .map(|mut f| {
                        f.publish_tail(|tail| emit(Data::Tail(tail)));
                        Some(Box::new(f))
                    }),
                Err(e) => Err(e),
            };
            emit(match loaded {
                Ok(f) => Data::Viewed(f),
                Err(e) => Data::Failed(e.to_string()),
            });
        });
    }

    /// The other client closed the session: OX becomes its owner again, so a send resumes it.
    fn leave_native(&mut self, id: &str) {
        self.claude_mut().sessions.remove(id);
        if let Some(t) = self.transcripts.get_mut(id) {
            t.loading = false;
            t.error = None;
        }
        self.ended_threads.insert(id.into());
        self.changed.transcript(id);
        self.changed
            .mark(Changed::THREADS | Changed::CONNECTION | Changed::ASK);
    }

    pub(super) fn viewed(&mut self, owner: &str, follower: Option<Box<history::Follower>>) {
        if !self.is_native_live(owner)
            && self.claude().sessions[owner]
                .viewer
                .as_ref()
                .is_some_and(|v| v.snapshot_only)
        {
            self.leave_native(owner);
            return;
        }
        if let Some(v) = self
            .claude_mut()
            .sessions
            .get_mut(owner)
            .and_then(|s| s.viewer.as_mut())
        {
            v.loading = false;
            let mut follower = follower;
            if let Some(f) = follower.as_mut() {
                for child in std::mem::take(&mut v.pending_children) {
                    f.attach_child(child);
                }
                for (tool, parent_tool) in std::mem::take(&mut v.pending_tools) {
                    f.watch_pending(tool, parent_tool);
                }
            }
            v.last_child_write = follower.as_ref().and_then(|f| f.last_child_write());
            v.follower = follower;
        }
    }
    pub(super) fn is_viewer(&self, owner: &str) -> bool {
        self.claude()
            .sessions
            .get(owner)
            .is_some_and(|s| s.viewer.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{Route, Runtime};
    use std::sync::{Mutex, mpsc};

    const ID: &str = "aaaaaaaa-1111-4111-8111-111111111111";

    fn row_json(kind: &str, project: &std::path::Path, text: &str) -> String {
        let uuid = format!(
            "00000000-0000-4000-8000-{:012}",
            text.bytes().fold(kind.len() as u64, |h, b| h
                .wrapping_mul(131)
                .wrapping_add(b as u64))
                % 1_000_000_000_000
        );
        let content = if kind == "user" {
            json!(text)
        } else {
            json!([{"type":"text","text":text}])
        };
        json!({"type":kind,"uuid":uuid,"cwd":project,"sessionId":ID,"entrypoint":"cli","message":{"role":kind,"id":uuid,"content":content}})
            .to_string()
            + "\n"
    }
    fn pump(store: &mut Store, rx: &mpsc::Receiver<LinkEvent>) {
        // Apply every update up to and including the end of one load.
        loop {
            let event = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let LinkEvent::Claude(update) = event else {
                panic!("claude link only")
            };
            let done = matches!(update.data, Data::Viewed(_) | Data::Failed(_));
            store.claude_event(update).unwrap();
            if done {
                break;
            }
        }
    }

    #[test]
    fn a_session_running_natively_is_shown_read_only_and_follows_its_journal() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().canonicalize().unwrap().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let profiles = Profiles {
            subscription: root.path().join("native"),
            api: root.path().join("relay"),
        };
        let dir = profiles.subscription.join("projects").join(
            project
                .to_string_lossy()
                .replace(|c: char| !c.is_ascii_alphanumeric(), "-"),
        );
        std::fs::create_dir_all(&dir).unwrap();
        let journal = dir.join(format!("{ID}.jsonl"));
        std::fs::write(
            &journal,
            row_json("user", &project, "hello") + &row_json("assistant", &project, "hi"),
        )
        .unwrap();
        let profile = Profile {
            project: project.clone(),
            route: Route {
                runtime: Runtime::Claude,
                billing: Billing::Subscription,
            },
            provider: SUBSCRIPTION_PROVIDER.into(),
        };
        let key = session_key(&profile.route.billing, ID);
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let launcher = Launcher {
            ox: PathBuf::new(),
            path: Default::default(),
            profiles,
            index: PathBuf::new(),
            aliases: vec![],
            alias_efforts: Default::default(),
            stock_clients: None,
        };
        let project_state = Project {
            launcher: Arc::new(launcher),
            deliver: Arc::new(move |e| {
                let _ = tx.lock().unwrap().send(e);
            }),
            sessions: Default::default(),
            catalog: Default::default(),
            asks: Default::default(),
            dispatching_worker: None,
            worker: None,
            worker_blank: None,
            worker_model: None,
            serial: 0,
            native: Default::default(),
            failed_before_send: Default::default(),
            children: Default::default(),
            history_loads: Default::default(),
            resume_efforts: Default::default(),
            usage_trackers: Default::default(),
        };
        let mut store = Store::with_link(profile, links::Link::Claude(Box::new(project_state)));
        store.state = Connection::Ready;
        store.remember_claude(row(&store.profile, key.clone(), "hello".into(), 1));
        store.claude_list();

        // Written a moment ago and no OX process: running elsewhere. Opening it must
        // not start a process; the history is read from the journal.
        store.select(&key).unwrap();
        assert!(store.is_native_live(&key));
        pump(&mut store, &rx);
        let t = store.transcript(&key).unwrap();
        assert!(
            t.is_ready() && t.error().is_none(),
            "{:?} {:?}",
            t.error(),
            store.notice()
        );
        assert!(!store.claude_has_live(&key));
        assert!(!store.can_send(Some(&key)) && !store.can_compose(Some(&key)));
        assert!(store.can_manage_thread(&key), "forkable into a new session");
        let before = store.transcript(&key).unwrap().len();

        // The other client keeps writing: the open view follows.
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&journal)
            .unwrap();
        std::io::Write::write_all(&mut f, row_json("user", &project, "more").as_bytes()).unwrap();
        f.set_modified(SystemTime::now() + Duration::from_secs(2))
            .unwrap();
        store.refresh_native(Instant::now(), true);
        pump(&mut store, &rx);
        assert!(store.transcript(&key).unwrap().len() > before);

        // A journal OX's own headless client wrote last is never a foreign session, however
        // fresh (an earlier host drove it before an upgrade).
        let mut row = serde_json::from_str::<Value>(&row_json("user", &project, "ours")).unwrap();
        row["entrypoint"] = "sdk-cli".into();
        std::io::Write::write_all(&mut f, format!("{row}\n").as_bytes()).unwrap();
        f.set_modified(SystemTime::now()).unwrap();
        store.refresh_native(Instant::now(), true);
        assert!(!store.is_native_live(&key));
        pump(&mut store, &rx);
        row["entrypoint"] = "cli".into();
        row["uuid"] = "00000000-0000-4000-8000-000000000999".into();
        std::io::Write::write_all(&mut f, format!("{row}\n").as_bytes()).unwrap();
        f.set_modified(SystemTime::now()).unwrap();
        store.refresh_native(Instant::now(), true);
        assert!(store.is_native_live(&key));
        pump(&mut store, &rx);

        // It goes quiet and the process is gone: OX owns it again and a send resumes it.
        f.set_modified(SystemTime::now() - Duration::from_secs(600))
            .unwrap();
        store.refresh_native(Instant::now(), true);
        pump(&mut store, &rx);
        store.refresh_native(Instant::now(), true);
        assert!(!store.is_native_live(&key));
        assert!(store.is_ended(&key) && store.can_compose(Some(&key)));
    }

    struct Rig {
        store: Store,
        rx: mpsc::Receiver<LinkEvent>,
        journal: PathBuf,
        project: PathBuf,
        key: String,
        _root: tempfile::TempDir,
    }
    fn rig(rows: usize) -> Rig {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().canonicalize().unwrap().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let profiles = Profiles {
            subscription: root.path().join("native"),
            api: root.path().join("relay"),
        };
        let dir = profiles.subscription.join("projects").join(
            project
                .to_string_lossy()
                .replace(|c: char| !c.is_ascii_alphanumeric(), "-"),
        );
        std::fs::create_dir_all(&dir).unwrap();
        let journal = dir.join(format!("{ID}.jsonl"));
        let mut body = String::new();
        for n in 0..rows {
            body += &row_json(
                if n % 2 == 0 { "user" } else { "assistant" },
                &project,
                &format!("message number {n}"),
            );
        }
        std::fs::write(&journal, body).unwrap();
        let profile = Profile {
            project: project.clone(),
            route: Route {
                runtime: Runtime::Claude,
                billing: Billing::Subscription,
            },
            provider: SUBSCRIPTION_PROVIDER.into(),
        };
        let key = session_key(&profile.route.billing, ID);
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let launcher = Launcher {
            ox: PathBuf::new(),
            path: Default::default(),
            profiles,
            index: PathBuf::new(),
            aliases: vec![],
            alias_efforts: Default::default(),
            stock_clients: None,
        };
        let project_state = Project {
            launcher: Arc::new(launcher),
            deliver: Arc::new(move |e| {
                let _ = tx.lock().unwrap().send(e);
            }),
            sessions: Default::default(),
            catalog: Default::default(),
            asks: Default::default(),
            dispatching_worker: None,
            worker: None,
            worker_blank: None,
            worker_model: None,
            serial: 0,
            native: Default::default(),
            failed_before_send: Default::default(),
            children: Default::default(),
            history_loads: Default::default(),
            resume_efforts: Default::default(),
            usage_trackers: Default::default(),
        };
        let mut store = Store::with_link(profile, links::Link::Claude(Box::new(project_state)));
        store.state = Connection::Ready;
        store.remember_claude(row(&store.profile, key.clone(), "hello".into(), 1));
        store.claude_list();
        store.select(&key).unwrap();
        Rig {
            store,
            rx,
            journal,
            project,
            key,
            _root: root,
        }
    }
    /// Apply one read; report whether any full-history batch was delivered.
    fn pump_kinds(store: &mut Store, rx: &mpsc::Receiver<LinkEvent>) -> (bool, bool) {
        let (mut full, mut tail) = (false, false);
        loop {
            let LinkEvent::Claude(update) = rx.recv_timeout(Duration::from_secs(20)).unwrap()
            else {
                panic!("claude link only")
            };
            full |= matches!(update.data, Data::History(_));
            tail |= matches!(update.data, Data::Tail(_));
            let done = matches!(update.data, Data::Viewed(_) | Data::Failed(_));
            store.claude_event(update).unwrap();
            if done {
                return (full, tail);
            }
        }
    }
    fn append(rig: &Rig, kind: &str, text: &str, age: u64) {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&rig.journal)
            .unwrap();
        std::io::Write::write_all(&mut f, row_json(kind, &rig.project, text).as_bytes()).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(age))
            .unwrap();
    }

    #[test]
    fn appended_rows_are_parsed_alone_and_appear_without_a_full_read() {
        let mut r = rig(4);
        assert_eq!(pump_kinds(&mut r.store, &r.rx), (true, false));
        let before = r.store.transcript(&r.key).unwrap().len();
        append(&r, "assistant", "a brand new reply", 0);
        r.store.refresh_native(Instant::now(), true);
        assert_eq!(pump_kinds(&mut r.store, &r.rx), (false, true));
        assert_eq!(r.store.transcript(&r.key).unwrap().len(), before + 1);

        // A line the writer has not finished is left for the next tick, then completes once.
        let half = row_json("user", &r.project, "split in two");
        let (a, b) = half.split_at(half.len() / 2);
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&r.journal)
            .unwrap();
        std::io::Write::write_all(&mut f, a.as_bytes()).unwrap();
        f.set_modified(SystemTime::now() + Duration::from_secs(3))
            .unwrap();
        r.store.refresh_native(Instant::now(), true);
        assert_eq!(pump_kinds(&mut r.store, &r.rx), (false, false));
        std::io::Write::write_all(&mut f, b.as_bytes()).unwrap();
        f.set_modified(SystemTime::now() + Duration::from_secs(4))
            .unwrap();
        r.store.refresh_native(Instant::now(), true);
        assert_eq!(pump_kinds(&mut r.store, &r.rx), (false, true));
        assert_eq!(r.store.transcript(&r.key).unwrap().len(), before + 2);

        // A truncated journal is read again from the start.
        std::fs::write(&r.journal, row_json("user", &r.project, "fresh start")).unwrap();
        std::fs::File::options()
            .append(true)
            .open(&r.journal)
            .unwrap()
            .set_modified(SystemTime::now() + Duration::from_secs(8))
            .unwrap();
        r.store.refresh_native(Instant::now(), true);
        assert!(pump_kinds(&mut r.store, &r.rx).0);
        assert_eq!(r.store.transcript(&r.key).unwrap().len(), 1);
    }

    fn append_parent_row(r: &Rig, value: Value) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&r.journal)
            .unwrap();
        writeln!(f, "{value}").unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(1))
            .unwrap();
    }

    fn append_agent_call(r: &Rig, background: bool) {
        let mut call: Value =
            serde_json::from_str(&row_json("assistant", &r.project, "launch")).unwrap();
        call["message"]["content"] = json!([{"type":"tool_use","name":"Agent","id":"call-child",
            "input":{"description":"Review","run_in_background":background}}]);
        append_parent_row(r, call);
    }

    fn append_agent_result(r: &Rig, status: &str) {
        let mut result: Value =
            serde_json::from_str(&row_json("user", &r.project, "result")).unwrap();
        result["message"]["content"] =
            json!([{"type":"tool_result","tool_use_id":"call-child","content":"Agent result."}]);
        result["toolUseResult"] = json!({"agentId":"a0","description":"Review","status":status});
        append_parent_row(r, result);
    }

    fn append_child_link(r: &Rig) {
        append_agent_call(r, true);
        append_agent_result(r, "async_launched");
    }

    fn child_row(r: &Rig, text: &str) -> String {
        let mut row: Value =
            serde_json::from_str(&row_json("assistant", &r.project, text)).unwrap();
        row["agentId"] = "a0".into();
        row["isSidechain"] = true.into();
        format!("{row}\n")
    }

    fn poll_view(r: &mut Rig) -> (bool, bool) {
        r.store.refresh_native(Instant::now(), true);
        if r.store.claude().sessions[&r.key]
            .viewer
            .as_ref()
            .unwrap()
            .loading
        {
            pump_kinds(&mut r.store, &r.rx)
        } else {
            (false, false)
        }
    }

    fn child_messages(r: &Rig) -> Vec<&str> {
        let child = child_key(&r.key, "call-child");
        let t = r.store.transcript(&child).unwrap();
        (0..t.len())
            .map(|i| {
                let Some(crate::transcript::Row::Message(key)) = t.row(i) else {
                    panic!("expected a child message")
                };
                let item = t.entry(key).unwrap();
                assert_eq!(item.revision, 0, "replayed child message");
                let Item::AgentMessage { text, .. } = &item.item else {
                    panic!("expected assistant output")
                };
                text.as_str()
            })
            .collect()
    }

    #[test]
    fn quiet_parent_follows_child_appends_once_across_partial_writes() {
        use std::io::Write;
        let mut r = rig(2);
        pump(&mut r.store, &r.rx);
        let dir = r.journal.with_extension("").join("subagents");
        std::fs::create_dir_all(&dir).unwrap();
        let mut file = std::fs::File::create(dir.join("agent-a0.jsonl")).unwrap();
        file.write_all(child_row(&r, "started").as_bytes()).unwrap();
        append_child_link(&r);
        assert_eq!(poll_view(&mut r), (false, true));
        assert_eq!(child_messages(&r), ["started"]);
        let parent_rows = r.store.transcript(&r.key).unwrap().len();

        let pending = child_row(&r, "still working");
        let (a, b) = pending.split_at(pending.len() / 2);
        file.write_all(a.as_bytes()).unwrap();
        assert_eq!(poll_view(&mut r), (false, false));
        file.write_all(b.as_bytes()).unwrap();
        assert_eq!(poll_view(&mut r), (false, true));
        assert_eq!(poll_view(&mut r), (false, false));
        assert_eq!(child_messages(&r), ["started", "still working"]);
        assert_eq!(r.store.transcript(&r.key).unwrap().len(), parent_rows);

        append(&r, "assistant", "parent resumed", 0);
        assert_eq!(poll_view(&mut r), (false, true));
        assert_eq!(child_messages(&r), ["started", "still working"]);
        assert_eq!(r.store.transcript(&r.key).unwrap().len(), parent_rows + 1);
    }

    #[test]
    fn linked_child_journal_can_appear_after_its_parent_goes_quiet() {
        let mut r = rig(2);
        pump(&mut r.store, &r.rx);
        append_child_link(&r);
        assert_eq!(poll_view(&mut r), (false, true));

        let dir = r.journal.with_extension("").join("subagents");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent-a0.jsonl"), child_row(&r, "created later")).unwrap();
        assert_eq!(poll_view(&mut r), (false, true));
        assert_eq!(child_messages(&r), ["created later"]);
    }

    #[test]
    fn replacing_a_live_child_journal_resets_only_what_is_shown_from_that_file() {
        let mut r = rig(2);
        pump(&mut r.store, &r.rx);
        let dir = r.journal.with_extension("").join("subagents");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("agent-a0.jsonl");
        std::fs::write(&path, child_row(&r, "before")).unwrap();
        append_child_link(&r);
        assert_eq!(poll_view(&mut r), (false, true));
        assert_eq!(child_messages(&r), ["before"]);
        let scope = crate::host_protocol::Scope {
            project: r.project.clone(),
            route: r.store.profile.route.clone(),
        };
        let child = child_key(&r.key, "call-child");
        let mut host = r.store.host_snapshot(&scope);
        let original = host.transcripts[&child].items[0].clone();
        r.store.changed = Default::default();

        // A rotated file can already be larger than the cursor and have the same timestamp.
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        let replacement = dir.join("replacement");
        let mut corrected: Value = serde_json::from_str(&child_row(&r, "before")).unwrap();
        corrected["message"]["content"][0]["text"] = "after the replacement".into();
        std::fs::write(&replacement, format!("{corrected}\n")).unwrap();
        std::fs::File::open(&replacement)
            .unwrap()
            .set_modified(before)
            .unwrap();
        std::fs::rename(replacement, &path).unwrap();
        poll_view(&mut r);
        assert_eq!(child_messages(&r), ["after the replacement"]);
        let dirty = std::mem::take(&mut r.store.changed);
        let changes = r.store.host_project(&scope, &dirty, &mut host);
        assert!(changes.iter().any(
            |c| matches!(c, crate::host_protocol::Change::Transcript { thread, timeline }
            if thread == &child && timeline.items[0].text == "after the replacement")
        ));
        let current = &host.transcripts[&child].items[0];
        assert_eq!(current.id, original.id);
        assert_eq!(current.revision, original.revision);
        assert_eq!(current.text, "after the replacement");
        assert_eq!(
            r.store
                .transcript(&r.key)
                .unwrap()
                .user_messages("message number 0", &[]),
            1
        );
        assert_eq!(poll_view(&mut r), (false, false));
    }

    #[test]
    fn foreground_child_output_arrives_before_the_parent_records_its_result() {
        let mut r = rig(2);
        pump(&mut r.store, &r.rx);
        append_agent_call(&r, false);
        assert_eq!(poll_view(&mut r), (false, true));
        assert!(child_messages(&r).is_empty());

        let dir = r.journal.with_extension("").join("subagents");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent-a0.jsonl"), child_row(&r, "looking")).unwrap();
        std::fs::write(
            dir.join("agent-a0.meta.json"),
            r#"{"toolUseId":"call-child"}"#,
        )
        .unwrap();
        assert_eq!(poll_view(&mut r), (false, true));
        assert_eq!(child_messages(&r), ["looking"]);
        append_agent_result(&r, "completed");
        assert_eq!(poll_view(&mut r), (false, true));
        assert_eq!(child_messages(&r), ["looking"]);
        assert_eq!(poll_view(&mut r), (false, false));
    }

    #[test]
    fn legacy_client_stays_live_while_only_its_child_writes() {
        let mut r = rig(2);
        pump(&mut r.store, &r.rx);
        append_child_link(&r);
        let dir = r.journal.with_extension("").join("subagents");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("agent-a0.jsonl");
        std::fs::write(&path, child_row(&r, "busy")).unwrap();
        poll_view(&mut r);

        let old = SystemTime::now() - Duration::from_secs(600);
        std::fs::File::open(&r.journal)
            .unwrap()
            .set_modified(old)
            .unwrap();
        poll_view(&mut r);
        poll_view(&mut r);
        assert!(r.store.is_native_live(&r.key));
        assert!(r.store.is_viewer(&r.key));

        std::fs::File::open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        poll_view(&mut r); // The reader sees the changed child timestamp.
        poll_view(&mut r); // No live owner: drain one last time.
        r.store.refresh_native(Instant::now(), true);
        assert!(!r.store.is_viewer(&r.key));
        assert!(!r.store.is_native_live(&r.key));
    }

    #[test]
    fn registered_client_exit_drains_child_once_then_releases_even_a_fresh_journal() {
        use std::io::Write;
        let mut r = rig(2);
        pump(&mut r.store, &r.rx);
        let registry = r
            .store
            .claude()
            .launcher
            .profiles
            .subscription
            .join("sessions");
        std::fs::create_dir_all(&registry).unwrap();
        let pid = std::process::id();
        let registration = registry.join(format!("{pid}.json"));
        std::fs::write(
            &registration,
            json!({"pid":pid,"sessionId":ID,"entrypoint":"cli"}).to_string(),
        )
        .unwrap();

        append_child_link(&r);
        let dir = r.journal.with_extension("").join("subagents");
        std::fs::create_dir_all(&dir).unwrap();
        let mut file = std::fs::File::create(dir.join("agent-a0.jsonl")).unwrap();
        file.write_all(child_row(&r, "started").as_bytes()).unwrap();
        poll_view(&mut r);
        assert!(r.store.is_native_live(&r.key));
        file.write_all(child_row(&r, "finished").as_bytes())
            .unwrap();
        std::fs::remove_file(registration).unwrap();
        assert_eq!(poll_view(&mut r), (false, true));
        assert_eq!(child_messages(&r), ["started", "finished"]);
        r.store.refresh_native(Instant::now(), true);
        assert!(!r.store.is_viewer(&r.key));
        assert!(!r.store.is_native_live(&r.key));
    }

    fn pump_history(store: &mut Store, rx: &mpsc::Receiver<LinkEvent>) {
        loop {
            let LinkEvent::Claude(update) = rx.recv_timeout(Duration::from_secs(20)).unwrap()
            else {
                panic!("claude link only")
            };
            let done = matches!(
                update.data,
                Data::Older(_) | Data::ChildLoaded(_) | Data::HistoryFailed(_)
            );
            store.claude_event(update).unwrap();
            if done {
                return;
            }
        }
    }

    #[test]
    fn a_large_journal_follows_within_one_tick() {
        let mut r = rig(20_000);
        assert!(pump_kinds(&mut r.store, &r.rx).0);
        let initial = r.store.transcript(&r.key).unwrap();
        let before = initial.len();
        assert!(before > 0 && before < 20_000, "tail-first initial load");
        assert!(initial.has_older(), "earlier pages remain on disk");
        append(&r, "assistant", "the newest message", 0);
        let started = Instant::now();
        r.store.refresh_native(started, true);
        assert_eq!(pump_kinds(&mut r.store, &r.rx), (false, true));
        assert!(
            started.elapsed() < EVERY,
            "follow took {:?}",
            started.elapsed()
        );
        assert_eq!(r.store.transcript(&r.key).unwrap().len(), before + 1);
        while r.store.transcript(&r.key).unwrap().has_older() {
            r.store.load_older(&r.key).unwrap();
            pump_history(&mut r.store, &r.rx);
        }
        assert_eq!(r.store.transcript(&r.key).unwrap().len(), 20_001);
    }

    #[test]
    fn a_journal_that_keeps_growing_is_followed_past_the_quiet_heuristic() {
        let mut r = rig(2);
        pump_kinds(&mut r.store, &r.rx);
        // Written, but the stamp looks 10 minutes old: the age rule says not live.
        append(&r, "assistant", "still working", 600);
        r.store.refresh_native(Instant::now(), true);
        assert!(!r.store.is_native_live(&r.key));
        assert!(
            pump_kinds(&mut r.store, &r.rx).1,
            "the new row still arrives"
        );
        assert!(r.store.is_viewer(&r.key));

        // Quiet and unmoved: let go. When it writes again the open thread re-attaches.
        r.store.refresh_native(Instant::now(), true);
        assert!(!r.store.is_viewer(&r.key));
        append(&r, "user", "back again", 0);
        r.store.refresh_native(Instant::now(), true);
        assert!(r.store.is_native_live(&r.key));
        assert!(r.store.is_viewer(&r.key), "re-attached to the live journal");
        pump_kinds(&mut r.store, &r.rx);
        assert_eq!(r.store.transcript(&r.key).unwrap().len(), 4);
    }

    fn append_as(rig: &Rig, entrypoint: &str, text: &str) {
        let row = row_json("user", &rig.project, text).replace(
            "\"entrypoint\":\"cli\"",
            &format!("\"entrypoint\":\"{entrypoint}\""),
        );
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&rig.journal)
            .unwrap();
        std::io::Write::write_all(&mut f, row.as_bytes()).unwrap();
        f.set_modified(SystemTime::now()).unwrap();
    }

    #[test]
    fn a_stock_continue_after_ox_ended_its_session_is_the_newest_owner() {
        let mut r = rig(2);
        // OX drove the session and ended it; its journal is as OX left it.
        let baseline = SystemTime::now() - Duration::from_secs(600);
        std::fs::File::options()
            .append(true)
            .open(&r.journal)
            .unwrap()
            .set_modified(baseline)
            .unwrap();
        r.store
            .claude_mut()
            .native
            .ox_seen
            .insert(r.key.clone(), Some(baseline));
        // OX's own headless write is fresh but is not a foreign owner.
        append_as(&r, live::HEADLESS_ENTRYPOINT, "reply written by OX");
        assert!(!r.store.native_live_now(&r.key));
        // `claude --continue` has no id on its argv: only its journal row names it.
        append_as(&r, "cli", "typed into stock claude --continue");
        assert!(r.store.native_live_now(&r.key));
        assert!(
            r.store.claude_resume_send(&r.key, None).is_err(),
            "no second writer"
        );
    }

    #[test]
    fn a_replaced_child_retires_nested_tools_that_its_new_journal_no_longer_names() {
        let mut r = rig(2);
        pump(&mut r.store, &r.rx);
        let dir = r.journal.with_extension("").join("subagents");
        std::fs::create_dir_all(&dir).unwrap();
        let child = dir.join("agent-a0.jsonl");
        let mut launch: Value = serde_json::from_str(&child_row(&r, "research")).unwrap();
        launch["message"]["content"] = json!([{"type":"tool_use","name":"Agent","id":"nested-tool","input":{"description":"Investigate"}}]);
        std::fs::write(&child, format!("{launch}\n")).unwrap();
        append_child_link(&r);
        assert_eq!(poll_view(&mut r), (false, true));
        let nested = child_key(&r.key, "nested-tool");
        assert!(r.store.transcript(&nested).is_some());
        r.store.select(&nested).unwrap();

        let fresh = dir.join("replacement");
        std::fs::write(&fresh, child_row(&r, "rewritten without a nested call")).unwrap();
        std::fs::rename(fresh, child).unwrap();
        assert!(poll_view(&mut r).0);
        assert!(r.store.transcript(&nested).is_none());
        assert!(r.store.catalog_row(&nested).is_none());
        assert_eq!(r.store.selected(), Some(r.key.as_str()));
        assert_eq!(child_messages(&r), ["rewritten without a nested call"]);
    }

    #[test]
    fn a_registry_makes_a_fresh_unregistered_journal_not_live() {
        let mut r = rig(2);
        append_as(&r, "cli", "written seconds ago by a closed terminal");
        let sessions = r
            .store
            .claude()
            .launcher
            .profiles
            .subscription
            .join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        // The registry exists and names no live owner of this session.
        assert!(!r.store.native_live_now(&r.key));
        // A stale entry whose pid is gone does not count either.
        std::fs::write(
            sessions.join("4294967295.json"),
            json!({"pid":4294967295u64,"sessionId":ID,"entrypoint":"cli"}).to_string(),
        )
        .unwrap();
        assert!(!r.store.native_live_now(&r.key));
        // Without a registry directory the journal's age still decides.
        let mut old = rig(2);
        append_as(&old, "cli", "fresh");
        assert!(old.store.native_live_now(&old.key));
    }

    #[test]
    fn a_terminal_handoff_rechecks_the_owner_of_a_browsed_journal() {
        let mut r = rig(2);
        pump(&mut r.store, &r.rx);
        let registry = r
            .store
            .claude()
            .launcher
            .profiles
            .subscription
            .join("sessions");
        std::fs::create_dir_all(&registry).unwrap();
        assert!(!r.store.native_live_now(&r.key));
        assert!(r.store.can_configure_saved_claude(&r.key));

        let pid = std::process::id();
        std::fs::write(
            registry.join(format!("{pid}.json")),
            json!({"pid":pid,"sessionId":ID,"entrypoint":"cli"}).to_string(),
        )
        .unwrap();
        assert!(!r.store.is_native_live(&r.key));
        let result = r.store.dispatch(crate::actions::Action::TerminalText(
            Some(r.key.clone()),
            "/terminal".into(),
        ));
        assert_eq!(
            result
                .err()
                .expect("terminal accepted another writer")
                .to_string(),
            HINT
        );
        assert!(r.store.is_native_live(&r.key));
        assert!(!r.store.in_terminal(&r.key));
        assert!(r.store.take_handoff().is_none());
    }

    #[test]
    fn a_quiet_registered_terminal_client_owns_the_session_despite_ox_history() {
        let mut r = rig(2);
        let baseline = SystemTime::now() - Duration::from_secs(600);
        std::fs::File::options()
            .append(true)
            .open(&r.journal)
            .unwrap()
            .set_modified(baseline)
            .unwrap();
        r.store
            .claude_mut()
            .native
            .ox_seen
            .insert(r.key.clone(), Some(baseline));
        assert!(!r.store.native_live_now(&r.key), "nobody else has it");
        // A live stock process registered the session; its journal is quiet.
        let sessions = r
            .store
            .claude()
            .launcher
            .profiles
            .subscription
            .join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::write(
            sessions.join(format!("{}.json", std::process::id())),
            json!({"pid":std::process::id(),"sessionId":ID,"entrypoint":"cli"}).to_string(),
        )
        .unwrap();
        assert!(r.store.native_live_now(&r.key));
    }

    fn cold_rig(body: &str) -> Rig {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().canonicalize().unwrap().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let profiles = Profiles {
            subscription: root.path().join("native"),
            api: root.path().join("relay"),
        };
        let dir = profiles.subscription.join("projects").join(
            project
                .to_string_lossy()
                .replace(|c: char| !c.is_ascii_alphanumeric(), "-"),
        );
        std::fs::create_dir_all(&dir).unwrap();
        let journal = dir.join(format!("{ID}.jsonl"));
        std::fs::write(&journal, body).unwrap();
        // Age the journal so it opens as a cold saved snapshot (not native-live).
        let old = SystemTime::now() - Duration::from_secs(600);
        std::fs::File::options()
            .append(true)
            .open(&journal)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let profile = Profile {
            project: project.clone(),
            route: Route {
                runtime: Runtime::Claude,
                billing: Billing::Subscription,
            },
            provider: SUBSCRIPTION_PROVIDER.into(),
        };
        let key = session_key(&profile.route.billing, ID);
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let launcher = Launcher {
            ox: PathBuf::new(),
            path: Default::default(),
            profiles,
            index: PathBuf::new(),
            aliases: vec![],
            alias_efforts: Default::default(),
            stock_clients: None,
        };
        let project_state = Project {
            launcher: Arc::new(launcher),
            deliver: Arc::new(move |e| {
                let _ = tx.lock().unwrap().send(e);
            }),
            sessions: Default::default(),
            catalog: Default::default(),
            asks: Default::default(),
            dispatching_worker: None,
            worker: None,
            worker_blank: None,
            worker_model: None,
            serial: 0,
            native: Default::default(),
            failed_before_send: Default::default(),
            children: Default::default(),
            history_loads: Default::default(),
            resume_efforts: Default::default(),
            usage_trackers: Default::default(),
        };
        let mut store = Store::with_link(profile, links::Link::Claude(Box::new(project_state)));
        store.state = Connection::Ready;
        store.remember_claude(row(&store.profile, key.clone(), "hello".into(), 1));
        store.claude_list();
        Rig {
            store,
            rx,
            journal,
            project,
            key,
            _root: root,
        }
    }

    fn snapshot_items(t: &crate::transcript::Transcript) -> Vec<(String, String, String)> {
        let mut out = Vec::new();
        for ix in 0..t.len() {
            match t.row(ix).unwrap() {
                crate::transcript::Row::Message(k) => {
                    let e = t.entry(k).unwrap();
                    out.push((
                        k.turn.clone(),
                        k.item.clone(),
                        format!("{:?}|{}", e.item, e.output),
                    ));
                }
                crate::transcript::Row::Tools(group) => {
                    for k in group {
                        let e = t.entry(k).unwrap();
                        out.push((
                            k.turn.clone(),
                            k.item.clone(),
                            format!("{:?}|{}", e.item, e.output),
                        ));
                    }
                }
            }
        }
        out
    }

    #[test]
    fn small_journal_loads_in_one_pass_without_older_cursor() {
        let mut r = rig(10);
        pump(&mut r.store, &r.rx);
        let t = r.store.transcript(&r.key).unwrap();
        assert!(t.is_ready());
        assert!(!t.has_older());
        assert_eq!(t.len(), 10);
    }

    #[test]
    fn multi_mb_journal_pages_back_to_exact_full_transcript_and_projects_earlier_deltas() {
        let mut r = cold_rig("");
        let mut body = String::new();
        let pad = "multi-byte-utf8-🚀-日本語-".repeat(120);
        for turn in 0..420 {
            let u = format!("00000000-0000-4000-8000-{:012}", turn * 4);
            let a = format!("00000000-0000-4000-8000-{:012}", turn * 4 + 1);
            let prompt = if turn == 150 {
                format!("huge-turn-{turn}: {}", "x".repeat(600_000))
            } else {
                format!("prompt-{turn}: {pad}")
            };
            body.push_str(&format!(
                "{}\n",
                json!({"type":"user","uuid":u,"cwd":r.project,"sessionId":ID,"entrypoint":"sdk-cli",
                    "message":{"role":"user","content":prompt}})
            ));
            if turn % 15 == 0 {
                let tid = format!("toolu_edit_{turn}");
                let tu = format!("00000000-0000-4000-8000-{:012}", turn * 4 + 2);
                let tr = format!("00000000-0000-4000-8000-{:012}", turn * 4 + 3);
                body.push_str(&format!(
                    "{}\n{}\n",
                    json!({"type":"assistant","uuid":tu,"cwd":r.project,"sessionId":ID,"entrypoint":"sdk-cli",
                        "message":{"id":format!("m_t_{turn}"),"role":"assistant",
                            "content":[{"type":"tool_use","id":tid,"name":"Edit","input":{"file_path":"src/lib.rs"}}]}}),
                    json!({"type":"user","uuid":tr,"cwd":r.project,"sessionId":ID,"entrypoint":"sdk-cli",
                        "toolUseResult":{"filePath":"src/lib.rs","structuredPatch":[{"oldStart":1,"oldLines":1,"newStart":1,"newLines":1,"lines":["-old","+new"]}]},
                        "message":{"role":"user","content":[{"type":"tool_result","tool_use_id":tid,"content":"ok"}]}})
                ));
            }
            body.push_str(&format!(
                "{}\n",
                json!({"type":"assistant","uuid":a,"cwd":r.project,"sessionId":ID,"entrypoint":"sdk-cli",
                    "message":{"id":format!("m_{turn}"),"role":"assistant",
                        "content":[{"type":"text","text":format!("reply-{turn}: {pad}")}]}})
            ));
        }
        assert!(body.len() > 2 * 1024 * 1024);
        std::fs::write(&r.journal, &body).unwrap();
        let old = SystemTime::now() - Duration::from_secs(600);
        std::fs::File::options()
            .append(true)
            .open(&r.journal)
            .unwrap()
            .set_modified(old)
            .unwrap();

        // Build ground-truth full transcript via Session::history.
        let saved = r
            .store
            .claude()
            .launcher
            .profiles
            .session(&r.project, ID, Origin::Subscription)
            .unwrap();
        let mut full_decoder = wire::Decoder::default();
        let mut full_transcript = crate::transcript::Transcript::default();
        let mut cur_turn = String::new();
        let mut pending = HashMap::<String, String>::new();
        saved
            .history(|record| {
                for event in full_decoder.decode_value(record)? {
                    if let wire::Event::Item {
                        id,
                        item,
                        completed,
                        output,
                        ..
                    } = event
                    {
                        if cur_turn.is_empty() || matches!(item, Item::UserMessage { .. }) {
                            cur_turn.clone_from(&id);
                        }
                        let turn = if completed {
                            pending.remove(&id).unwrap_or_else(|| cur_turn.clone())
                        } else {
                            pending
                                .entry(id.clone())
                                .or_insert_with(|| cur_turn.clone())
                                .clone()
                        };
                        full_transcript.observe_item(turn, id, item, completed, output);
                    }
                }
                Ok(())
            })
            .unwrap();
        let expected = snapshot_items(&full_transcript);

        // Cold open reads only the tail, releases the temporary viewer, and sets has_older().
        r.store.select(&r.key).unwrap();
        pump(&mut r.store, &r.rx);
        assert!(
            !r.store.is_viewer(&r.key),
            "snapshot-only viewer should release after initial tail load"
        );
        let initial = r.store.transcript(&r.key).unwrap();
        assert!(initial.is_ready() && initial.has_older());
        assert!(initial.len() < full_transcript.len());

        let scope = crate::host_protocol::Scope {
            project: r.project.clone(),
            route: r.store.profile.route.clone(),
        };
        let mut host = r.store.host_snapshot(&scope);
        r.store.changed = Default::default();

        let mut pages = 0;
        while r.store.transcript(&r.key).unwrap().has_older() {
            r.store.load_older(&r.key).unwrap();
            assert!(r.store.transcript(&r.key).unwrap().is_loading());
            pump_history(&mut r.store, &r.rx);
            assert!(!r.store.transcript(&r.key).unwrap().is_loading());
            let dirty = std::mem::take(&mut r.store.changed);
            let changes = r.store.host_project(&scope, &dirty, &mut host);
            assert!(
                changes
                    .iter()
                    .any(|c| matches!(c, crate::host_protocol::Change::Earlier { thread, items } if thread == &r.key && !items.is_empty())),
                "expected Change::Earlier on page {pages}"
            );
            assert!(
                !changes
                    .iter()
                    .any(|c| matches!(c, crate::host_protocol::Change::Transcript { thread, .. } if thread == &r.key)),
                "load_older must not reset the whole transcript"
            );
            pages += 1;
        }
        assert!(pages >= 4);

        let paged = r.store.transcript(&r.key).unwrap();
        assert!(!paged.has_older());
        assert_eq!(snapshot_items(paged), expected);
        assert_eq!(
            paged.reviews.turns().count(),
            full_transcript.reviews.turns().count()
        );
    }

    #[test]
    fn lazy_subagent_loading_defers_child_reads_supports_paging_sidecars_and_grandchildren() {
        let mut r = cold_rig("");
        let make_row = |kind: &str, uuid: &str, content: Value, extra: Option<(&str, Value)>| {
            let mut v = json!({
                "type": kind,
                "uuid": uuid,
                "cwd": r.project,
                "sessionId": ID,
                "entrypoint": "sdk-cli",
                "message": {"role": kind, "id": uuid, "content": content}
            });
            if let Some((k, val)) = extra {
                v[k] = val;
            }
            format!("{v}\n")
        };

        // Parent has 4 subagents: small (with grandchild), large (> 512 KiB), foreground
        // (resolved via sidecar .meta.json), and an unopened sibling.
        let mut parent_body = String::new();
        parent_body += &make_row("user", "u-1", json!("run subagents"), None);
        parent_body += &make_row(
            "assistant",
            "a-1",
            json!([
                {"type":"tool_use","name":"Agent","id":"call-small","input":{"description":"Small child"}},
                {"type":"tool_use","name":"Agent","id":"call-large","input":{"description":"Large child"}},
                {"type":"tool_use","name":"Agent","id":"call-fg","input":{"description":"Foreground child"}},
                {"type":"tool_use","name":"Agent","id":"call-unopened","input":{"description":"Unopened child"}}
            ]),
            None,
        );
        parent_body += &make_row(
            "user",
            "r-small",
            json!([{"type":"tool_result","tool_use_id":"call-small","content":"done"}]),
            Some((
                "toolUseResult",
                json!({"agentId":"a0","description":"Small child","status":"completed"}),
            )),
        );
        parent_body += &make_row(
            "user",
            "r-large",
            json!([{"type":"tool_result","tool_use_id":"call-large","content":"done"}]),
            Some((
                "toolUseResult",
                json!({"agentId":"a1","description":"Large child","status":"completed"}),
            )),
        );
        parent_body += &make_row(
            "user",
            "r-unopened",
            json!([{"type":"tool_result","tool_use_id":"call-unopened","content":"done"}]),
            Some((
                "toolUseResult",
                json!({"agentId":"a2","description":"Unopened child","status":"completed"}),
            )),
        );
        std::fs::write(&r.journal, parent_body).unwrap();
        let old = SystemTime::now() - Duration::from_secs(600);
        std::fs::File::options()
            .append(true)
            .open(&r.journal)
            .unwrap()
            .set_modified(old)
            .unwrap();

        // Notice: `subagents/` does NOT exist yet when opening the parent.
        r.store.select(&r.key).unwrap();
        pump(&mut r.store, &r.rx);

        let small = child_key(&r.key, "call-small");
        let large = child_key(&r.key, "call-large");
        let fg = child_key(&r.key, "call-fg");
        let unopened = child_key(&r.key, "call-unopened");
        for child in [&small, &large, &fg, &unopened] {
            let row = r.store.catalog_row(child).expect("child row registered");
            assert_eq!(row.parent_thread_id.as_deref(), Some(r.key.as_str()));
            assert!(row.worker);
            let t = r.store.transcript(child).expect("placeholder transcript");
            assert!(!t.is_ready() && t.is_empty(), "child must not load eagerly");
        }

        // Now materialize the subagent journals on disk after parent open finished.
        let subagents = r.journal.with_extension("").join("subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        let child_line = |agent: &str,
                          kind: &str,
                          uuid: &str,
                          content: Value,
                          extra: Option<(&str, Value)>| {
            let mut v = json!({
                "type": kind,
                "uuid": uuid,
                "agentId": agent,
                "isSidechain": true,
                "cwd": r.project,
                "sessionId": ID,
                "message": {"role": kind, "id": if agent == "a1" && kind == "assistant" { "shared-message" } else { uuid }, "content": content}
            });
            if let Some((k, val)) = extra {
                v[k] = val;
            }
            format!("{v}\n")
        };

        // Child 1 (`a0`) has a message and launches a nested grandchild (`call-grand` -> `g0`).
        let small_body = child_line(
            "a0",
            "assistant",
            "c0-1",
            json!([
                {"type":"text","text":"from small child"},
                {"type":"tool_use","name":"Agent","id":"call-grand","input":{"description":"Grandchild"}}
            ]),
            None,
        ) + &child_line(
            "a0",
            "user",
            "c0-2",
            json!([{"type":"tool_result","tool_use_id":"call-grand","content":"grand done"}]),
            Some((
                "toolUseResult",
                json!({"agentId":"g0","description":"Grandchild","status":"completed"}),
            )),
        );
        std::fs::write(subagents.join("agent-a0.jsonl"), small_body).unwrap();
        std::fs::write(
            subagents.join("agent-g0.jsonl"),
            child_line(
                "g0",
                "assistant",
                "g0-1",
                json!([{"type":"text","text":"from grandchild"}]),
                None,
            ),
        )
        .unwrap();

        // Child 2 (`a1`) is > 650 KiB so it exercises tail-first + load_older on a child.
        let mut large_body = String::new();
        let pad = "child-turn-".repeat(120);
        for i in 0..320 {
            large_body += &child_line(
                "a1",
                "user",
                &format!("l-u-{i}"),
                json!(format!("child-prompt-{i}: {pad}")),
                None,
            );
            large_body += &child_line(
                "a1",
                "assistant",
                &format!("l-a-{i}"),
                json!([{"type":"text","text":format!("child-reply-{i}: {pad}")}]),
                None,
            );
        }
        assert!(large_body.len() > 650 * 1024);
        std::fs::write(subagents.join("agent-a1.jsonl"), large_body).unwrap();

        // Child 3 (`fg`) has no toolUseResult.agentId; resolved lazily via .meta.json sidecar.
        std::fs::write(
            subagents.join("agent-fg.meta.json"),
            r#"{"toolUseId":"call-fg"}"#,
        )
        .unwrap();
        std::fs::write(
            subagents.join("agent-fg.jsonl"),
            child_line(
                "fg",
                "assistant",
                "fg-1",
                json!([{"type":"text","text":"from foreground sidecar"}]),
                None,
            ),
        )
        .unwrap();

        // 1) Opening small child loads it and registers its grandchild lazily.
        r.store.select(&small).unwrap();
        assert!(r.store.transcript(&small).unwrap().is_loading());
        pump_history(&mut r.store, &r.rx);
        let small_t = r.store.transcript(&small).unwrap();
        assert!(small_t.is_ready() && !small_t.is_loading() && !small_t.has_older());
        assert_eq!(small_t.len(), 2); // text + AgentOperation tool

        let grand = child_key(&r.key, "call-grand");
        assert_eq!(
            r.store
                .catalog_row(&grand)
                .unwrap()
                .parent_thread_id
                .as_deref(),
            Some(small.as_str())
        );
        assert!(!r.store.transcript(&grand).unwrap().is_ready());
        r.store.select(&grand).unwrap();
        pump_history(&mut r.store, &r.rx);
        assert!(r.store.transcript(&grand).unwrap().is_ready());
        assert_eq!(r.store.transcript(&grand).unwrap().len(), 1);

        // 2) Opening large child loads its tail first, then load_older pages all 640 items.
        r.store.select(&large).unwrap();
        pump_history(&mut r.store, &r.rx);
        let large_t = r.store.transcript(&large).unwrap();
        assert!(large_t.is_ready() && large_t.has_older());
        assert!(large_t.len() < 640);
        while r.store.transcript(&large).unwrap().has_older() {
            r.store.load_older(&large).unwrap();
            pump_history(&mut r.store, &r.rx);
        }
        assert_eq!(r.store.transcript(&large).unwrap().len(), 640);
        // A fresh decoder for each page must agree with a single replay decoder, even
        // when distinct records on both sides of the page boundary share message.id.
        let saved = r
            .store
            .claude()
            .launcher
            .saved_session(&r.store.profile, ID, false)
            .unwrap();
        let mut decoder = wire::Decoder::default();
        let mut replayed = Vec::new();
        saved
            .history(|row| {
                for event in decoder.decode_value(row)? {
                    if let wire::Event::Item {
                        scope,
                        id,
                        item: Item::AgentMessage { text, .. },
                        ..
                    } = event
                        && scope.parent_tool_use_id.as_deref() == Some("call-large")
                    {
                        replayed.push((id, text));
                    }
                }
                Ok(())
            })
            .unwrap();
        let large_t = r.store.transcript(&large).unwrap();
        let paged: Vec<_> = (0..large_t.len())
            .filter_map(|i| {
                let crate::transcript::Row::Message(key) = large_t.row(i)? else {
                    return None;
                };
                let Item::AgentMessage { text, .. } = &large_t.entry(key)?.item else {
                    return None;
                };
                Some((key.item.clone(), text.clone()))
            })
            .collect();
        assert_eq!(paged.len(), 320);
        assert_eq!(paged, replayed);

        // 3) Opening foreground child resolves its sidecar on demand.
        r.store.select(&fg).unwrap();
        pump_history(&mut r.store, &r.rx);
        let fg_t = r.store.transcript(&fg).unwrap();
        assert!(fg_t.is_ready() && fg_t.len() == 1);

        // 4) Unopened sibling remains untouched and unloaded.
        let unopened_t = r.store.transcript(&unopened).unwrap();
        assert!(!unopened_t.is_ready() && unopened_t.is_empty());
    }

    #[test]
    fn lazily_opened_child_in_a_live_viewer_follows_subsequent_appends() {
        use std::io::Write;
        let mut r = cold_rig("");
        std::fs::write(
            &r.journal,
            row_json("user", &r.project, "hello") + &row_json("assistant", &r.project, "hi"),
        )
        .unwrap();
        // Put the child link AND initial child file on disk BEFORE opening the live viewer.
        let dir = r.journal.with_extension("").join("subagents");
        std::fs::create_dir_all(&dir).unwrap();
        let child_path = dir.join("agent-a0.jsonl");
        std::fs::write(&child_path, child_row(&r, "initial child")).unwrap();
        append_child_link(&r);
        r.store.select(&r.key).unwrap();
        pump(&mut r.store, &r.rx);
        assert!(r.store.is_viewer(&r.key));

        let child = child_key(&r.key, "call-child");
        assert!(
            !r.store.transcript(&child).unwrap().is_ready(),
            "historical child is lazy on initial open"
        );

        // Selecting the child loads it lazily AND attaches it to the active live viewer.
        r.store.select(&child).unwrap();
        pump_history(&mut r.store, &r.rx);
        assert!(r.store.transcript(&child).unwrap().is_ready());
        assert_eq!(child_messages(&r), ["initial child"]);

        // Subsequent appends to the child file now stream live on poll.
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&child_path)
            .unwrap();
        f.write_all(child_row(&r, "appended live").as_bytes())
            .unwrap();
        assert_eq!(poll_view(&mut r), (false, true));
        assert_eq!(child_messages(&r), ["initial child", "appended live"]);
    }

    #[test]
    fn fork_close_reopen_load_older_uses_the_forks_own_journal() {
        const FORK_ID: &str = "bbbbbbbb-2222-4222-8222-222222222222";
        let mut r = cold_rig("");
        let dir = r.journal.parent().unwrap().to_path_buf();
        let old = SystemTime::now() - Duration::from_secs(600);
        let pad = "source-padding-".repeat(160);
        let mut source_body = String::new();
        for i in 0..260 {
            let u = format!("00000000-0000-4000-8000-{:012}", i * 2);
            let a = format!("00000000-0000-4000-8000-{:012}", i * 2 + 1);
            source_body.push_str(&format!(
                "{}\n{}\n",
                json!({"type":"user","uuid":u,"cwd":r.project,"sessionId":ID,"entrypoint":"sdk-cli",
                    "message":{"role":"user","content":format!("source-turn-{i}: {pad}")}}),
                json!({"type":"assistant","uuid":a,"cwd":r.project,"sessionId":ID,"entrypoint":"sdk-cli",
                    "message":{"id":format!("sm_{i}"),"role":"assistant","content":[{"type":"text","text":format!("source-reply-{i}")}]}})
            ));
        }
        assert!(source_body.len() > 600 * 1024);
        std::fs::write(&r.journal, &source_body).unwrap();
        std::fs::File::options()
            .append(true)
            .open(&r.journal)
            .unwrap()
            .set_modified(old)
            .unwrap();

        // 1) Simulate initial fork load of `FORK_ID` from source `ID`: cursor encodes `ID:<offset>`.
        let fork_key = session_key(&r.store.profile.route.billing, FORK_ID);
        r.store
            .remember_claude(row(&r.store.profile, fork_key.clone(), "Fork".into(), 2));
        r.store.claude_list();
        let saved_source = r
            .store
            .claude()
            .launcher
            .profiles
            .session(&r.project, ID, Origin::Subscription)
            .unwrap();
        r.store.claude_mut().sessions.insert(
            fork_key.clone(),
            Process {
                generation: 1,
                initialized: true,
                ..Default::default()
            },
        );
        let (btx, brx) = mpsc::channel();
        let alive = r.store.claude().sessions[&fork_key].events.lifetime();
        let profile = r.store.profile.clone();
        let fk = fork_key.clone();
        let handle = std::thread::spawn(move || {
            history::load(&profile, &fk, &saved_source, &alive, |batch| {
                btx.send(batch).unwrap();
            })
            .unwrap();
        });
        while let Ok(batch) = brx.recv() {
            batch.apply(&mut r.store, &fork_key);
        }
        handle.join().unwrap();
        let t = r.store.transcripts.get_mut(&fork_key).unwrap();
        t.loading = false;
        t.ready = true;
        t.verified = true;
        assert!(t.has_older());
        assert!(
            t.older_cursor()
                .is_some_and(|c| c.starts_with(&format!("{ID}:"))),
            "fork initial cursor must reference source journal"
        );

        // Load one older page right after fork: must read from source `ID`.
        let before_source_page = r.store.transcript(&fork_key).unwrap().len();
        r.store.load_older(&fork_key).unwrap();
        pump_history(&mut r.store, &r.rx);
        assert!(r.store.transcript(&fork_key).unwrap().len() > before_source_page);

        // 2) Close the fork and write its own larger journal `FORK_ID.jsonl` (> source len).
        r.store.claude_end(&fork_key).unwrap();
        let mut fork_body = String::new();
        for i in 0..380 {
            let u = format!("11111111-0000-4000-8000-{:012}", i * 2);
            let a = format!("11111111-0000-4000-8000-{:012}", i * 2 + 1);
            fork_body.push_str(&format!(
                "{}\n{}\n",
                json!({"type":"user","uuid":u,"cwd":r.project,"sessionId":FORK_ID,"entrypoint":"sdk-cli",
                    "message":{"role":"user","content":format!("fork-turn-{i}: {pad}")}}),
                json!({"type":"assistant","uuid":a,"cwd":r.project,"sessionId":FORK_ID,"entrypoint":"sdk-cli",
                    "message":{"id":format!("fm_{i}"),"role":"assistant","content":[{"type":"text","text":format!("fork-reply-{i}")}]}})
            ));
        }
        assert!(fork_body.len() > source_body.len() + 200 * 1024);
        let fork_journal = dir.join(format!("{FORK_ID}.jsonl"));
        std::fs::write(&fork_journal, &fork_body).unwrap();
        std::fs::File::options()
            .append(true)
            .open(&fork_journal)
            .unwrap()
            .set_modified(old)
            .unwrap();

        // 3) Reopen the fork and page all the way back to byte 0 of `FORK_ID.jsonl`.
        r.store.select(&fork_key).unwrap();
        pump(&mut r.store, &r.rx);
        let reopened = r.store.transcript(&fork_key).unwrap();
        assert!(reopened.is_ready() && reopened.has_older());
        assert!(
            reopened
                .older_cursor()
                .is_some_and(|c| c.starts_with(&format!("{FORK_ID}:"))),
            "reopened fork cursor must reference the fork's own journal"
        );
        while r.store.transcript(&fork_key).unwrap().has_older() {
            r.store.load_older(&fork_key).unwrap();
            pump_history(&mut r.store, &r.rx);
        }
        let final_t = r.store.transcript(&fork_key).unwrap();
        assert!(final_t.error().is_none(), "{:?}", final_t.error());
        assert_eq!(final_t.len(), 760);
        assert_eq!(
            final_t.user_messages(&format!("fork-turn-0: {pad}"), &[]),
            1
        );
    }

    #[test]
    fn attached_child_preserves_decoder_state_for_inflight_tools_and_multiblock_messages() {
        use std::io::Write;
        let mut r = cold_rig("");
        std::fs::write(
            &r.journal,
            row_json("user", &r.project, "hello") + &row_json("assistant", &r.project, "hi"),
        )
        .unwrap();
        let dir = r.journal.with_extension("").join("subagents");
        std::fs::create_dir_all(&dir).unwrap();
        let child_path = dir.join("agent-a0.jsonl");
        let child_line =
            |kind: &str, uuid: &str, msg_id: &str, content: Value, extra: Option<(&str, Value)>| {
                let mut v = json!({
                    "type": kind,
                    "uuid": uuid,
                    "agentId": "a0",
                    "isSidechain": true,
                    "cwd": r.project,
                    "sessionId": ID,
                    "message": {"role": kind, "id": msg_id, "content": content}
                });
                if let Some((k, val)) = extra {
                    v[k] = val;
                }
                format!("{v}\n")
            };

        // The thinking and text records share a message ID across the attach boundary.
        let tool = child_line(
            "assistant",
            "c-tool",
            "msg_tool",
            json!([{"type":"tool_use","id":"toolu_bash_1","name":"Bash","input":{"command":"npm test"}}]),
            None,
        );
        let thinking = child_line(
            "assistant",
            "c-think",
            "msg_split",
            json!([{"type":"thinking","thinking":"working out the plan"}]),
            None,
        );
        let thinking_id = format!("journal:{}:0", tool.len());
        let text_id = format!("journal:{}:0", tool.len() + thinking.len());
        std::fs::write(&child_path, tool + &thinking).unwrap();
        append_child_link(&r);

        r.store.select(&r.key).unwrap();
        pump(&mut r.store, &r.rx);
        let child = child_key(&r.key, "call-child");
        r.store.select(&child).unwrap();
        pump_history(&mut r.store, &r.rx);
        assert!(r.store.transcript(&child).unwrap().is_ready());

        // Append block 1 (text) of the SAME `msg_split` AND the `tool_result` for `toolu_bash_1`.
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&child_path)
            .unwrap();
        f.write_all(
            (child_line(
                "assistant",
                "c-text",
                "msg_split",
                json!([{"type":"text","text":"after thinking"}]),
                None,
            ) + &child_line(
                "user",
                "c-res",
                "u-res",
                json!([{"type":"tool_result","tool_use_id":"toolu_bash_1","content":"all green"}]),
                Some(("toolUseResult", json!({"stdout":"all green","exitCode":0}))),
            ))
                .as_bytes(),
        )
        .unwrap();

        assert_eq!(poll_view(&mut r), (false, true));
        let t = r.store.transcript(&child).unwrap();
        let items = snapshot_items(t);
        assert!(
            items.iter().any(|(_, id, desc)| id == &thinking_id
                && desc.contains("Reasoning")
                && desc.contains("working out the plan")),
            "thinking block must not be overwritten: {items:?}"
        );
        assert!(
            items.iter().any(|(_, id, desc)| id == &text_id
                && desc.contains("AgentMessage")
                && desc.contains("after thinking")),
            "text block must have its own record identity: {items:?}"
        );
        assert!(
            items.iter().any(|(_, id, desc)| id == "toolu_bash_1"
                && desc.contains("CommandExecution")
                && desc.contains("npm test")
                && desc.contains("completed")
                && desc.contains("all green")),
            "in-flight tool must complete with original command and input: {items:?}"
        );
    }

    #[test]
    fn live_viewer_keeps_running_and_pending_subagents_alive_and_discovers_late_sidecars() {
        let mut r = cold_rig("");
        let mut parent = row_json("user", &r.project, "start");
        let mut call: Value =
            serde_json::from_str(&row_json("assistant", &r.project, "launch")).unwrap();
        call["message"]["content"] = json!([
            {"type":"tool_use","name":"Agent","id":"call-bg","input":{"description":"Bg","run_in_background":true}},
            {"type":"tool_use","name":"Agent","id":"call-fg","input":{"description":"Fg","run_in_background":false}}
        ]);
        let mut bg_res: Value = serde_json::from_str(&row_json("user", &r.project, "res")).unwrap();
        bg_res["message"]["content"] =
            json!([{"type":"tool_result","tool_use_id":"call-bg","content":"launched"}]);
        bg_res["toolUseResult"] =
            json!({"agentId":"bg0","description":"Bg","status":"async_launched"});
        parent.push_str(&format!("{call}\n{bg_res}\n"));
        std::fs::write(&r.journal, parent).unwrap();

        // Background child file exists and is fresh; foreground sidecar does NOT exist yet.
        let dir = r.journal.with_extension("").join("subagents");
        std::fs::create_dir_all(&dir).unwrap();
        let bg_path = dir.join("agent-bg0.jsonl");
        let mut bg_row: Value = serde_json::from_str(&child_row(&r, "bg working")).unwrap();
        bg_row["agentId"] = "bg0".into();
        std::fs::write(&bg_path, format!("{bg_row}\n")).unwrap();

        r.store.select(&r.key).unwrap();
        pump(&mut r.store, &r.rx);
        assert!(r.store.is_viewer(&r.key));

        let bg = child_key(&r.key, "call-bg");
        let fg = child_key(&r.key, "call-fg");
        // Neither child was eagerly parsed on parent open.
        assert!(!r.store.transcript(&bg).unwrap().is_ready());
        assert!(!r.store.transcript(&fg).unwrap().is_ready());

        // Aging the parent while `agent-bg0.jsonl` is still fresh keeps the legacy viewer alive
        // via stat-only mtime monitoring without ever parsing `agent-bg0.jsonl`.
        let old = SystemTime::now() - Duration::from_secs(600);
        std::fs::File::open(&r.journal)
            .unwrap()
            .set_modified(old)
            .unwrap();
        poll_view(&mut r);
        poll_view(&mut r);
        assert!(r.store.is_native_live(&r.key));
        assert!(r.store.is_viewer(&r.key));
        assert!(!r.store.transcript(&bg).unwrap().is_ready());

        // Opening the foreground child BEFORE its `.meta.json` exists must NOT freeze it empty.
        r.store.select(&fg).unwrap();
        pump_history(&mut r.store, &r.rx);
        assert!(!r.store.transcript(&fg).unwrap().is_ready());

        // Once `.meta.json` + `.jsonl` appear, the next live tick discovers and populates it.
        let mut fg_row: Value =
            serde_json::from_str(&child_row(&r, "arrived via late sidecar")).unwrap();
        fg_row["agentId"] = "fg0".into();
        std::fs::write(dir.join("agent-fg0.jsonl"), format!("{fg_row}\n")).unwrap();
        std::fs::write(
            dir.join("agent-fg0.meta.json"),
            r#"{"toolUseId":"call-fg"}"#,
        )
        .unwrap();
        assert_eq!(poll_view(&mut r), (false, true));
        let fg_t = r.store.transcript(&fg).unwrap();
        assert!(fg_t.is_ready() && fg_t.len() == 1);
    }

    #[test]
    fn follower_reload_on_large_journal_does_not_retire_out_of_window_children() {
        use std::io::Write;
        let mut r = cold_rig("");
        let mut body = String::new();
        // Put `call-old` near byte 0 (well outside the 512 KiB tail window).
        let mut call: Value =
            serde_json::from_str(&row_json("assistant", &r.project, "old-launch")).unwrap();
        call["message"]["content"] = json!([
            {"type":"tool_use","name":"Agent","id":"call-old","input":{"description":"Old child"}}
        ]);
        let mut res: Value =
            serde_json::from_str(&row_json("user", &r.project, "old-res")).unwrap();
        res["message"]["content"] =
            json!([{"type":"tool_result","tool_use_id":"call-old","content":"done"}]);
        res["toolUseResult"] =
            json!({"agentId":"old0","description":"Old child","status":"completed"});
        body.push_str(&row_json("user", &r.project, "start"));
        body.push_str(&format!("{call}\n{res}\n"));
        call["uuid"] = "33333333-0000-4000-8000-000000000001".into();
        call["message"]["id"] = call["uuid"].clone();
        call["message"]["content"][0]["id"] = "call-child".into();
        res["uuid"] = "33333333-0000-4000-8000-000000000002".into();
        res["message"]["id"] = res["uuid"].clone();
        res["message"]["content"][0]["tool_use_id"] = "call-child".into();
        res["toolUseResult"]["agentId"] = "a0".into();
        body.push_str(&format!("{call}\n{res}\n"));

        let pad = "filler-message-".repeat(180);
        for i in 0..260 {
            let u = format!("22222222-0000-4000-8000-{:012}", i * 2);
            let a = format!("22222222-0000-4000-8000-{:012}", i * 2 + 1);
            body.push_str(&format!(
                "{}\n{}\n",
                json!({"type":"user","uuid":u,"cwd":r.project,"sessionId":ID,"entrypoint":"cli",
                    "message":{"role":"user","content":format!("turn-{i}: {pad}")}}),
                json!({"type":"assistant","uuid":a,"cwd":r.project,"sessionId":ID,"entrypoint":"cli",
                    "message":{"id":format!("m_{i}"),"role":"assistant","content":[{"type":"text","text":format!("reply-{i}")}]}})
            ));
        }
        assert!(body.len() > 700 * 1024);
        std::fs::write(&r.journal, &body).unwrap();

        let dir = r.journal.with_extension("").join("subagents");
        std::fs::create_dir_all(&dir).unwrap();
        let old_path = dir.join("agent-old0.jsonl");
        let other_path = dir.join("agent-a0.jsonl");
        let old_row = |r: &Rig, text| {
            let mut row: Value = serde_json::from_str(&child_row(r, text)).unwrap();
            row["agentId"] = "old0".into();
            format!("{row}\n")
        };
        std::fs::write(&old_path, old_row(&r, "old child msg")).unwrap();
        std::fs::write(&other_path, child_row(&r, "before replacement")).unwrap();

        // Open live viewer (tail-only), page back to discover `call-old`, and lazily open it.
        r.store.select(&r.key).unwrap();
        pump(&mut r.store, &r.rx);
        assert!(r.store.is_viewer(&r.key));
        while r.store.transcript(&r.key).unwrap().has_older() {
            r.store.load_older(&r.key).unwrap();
            pump_history(&mut r.store, &r.rx);
        }
        let old_key = child_key(&r.key, "call-old");
        r.store.select(&old_key).unwrap();
        pump_history(&mut r.store, &r.rx);
        assert!(r.store.transcript(&old_key).unwrap().is_ready());
        r.store.select(&child_key(&r.key, "call-child")).unwrap();
        pump_history(&mut r.store, &r.rx);
        assert_eq!(child_messages(&r), ["before replacement"]);

        let append_old = |r: &Rig, text| {
            std::fs::OpenOptions::new()
                .append(true)
                .open(&old_path)
                .unwrap()
                .write_all(old_row(r, text).as_bytes())
                .unwrap();
        };
        let assert_old_messages = |r: &Rig, expected: &[&str]| {
            let t = r.store.transcript(&old_key).unwrap();
            assert!(t.is_ready());
            assert_eq!(t.len(), expected.len());
            for (i, expected) in expected.iter().enumerate() {
                let Some(crate::transcript::Row::Message(key)) = t.row(i) else {
                    panic!("expected a child message");
                };
                let entry = t.entry(key).unwrap();
                assert_eq!(entry.revision, 0, "replayed child message");
                assert!(matches!(&entry.item, Item::AgentMessage { text, .. } if text == expected));
            }
        };

        // The first watch advances before the second detects replacement. Deliver those
        // unpublished items alongside the reload, exactly once.
        append_old(&r, "before sibling invalidation");
        let replacement = dir.join("replacement");
        std::fs::write(&replacement, child_row(&r, "after replacement")).unwrap();
        std::fs::rename(&replacement, &other_path).unwrap();
        assert_eq!(poll_view(&mut r), (true, true));
        assert_eq!(child_messages(&r), ["after replacement"]);
        let mut expected = vec!["old child msg", "before sibling invalidation"];
        assert_old_messages(&r, &expected);

        // Touch the parent's mtime without growing it so `advance` returns `Ok(false)` and
        // `Follower::load` reloads only the 512 KiB tail window (`chunk.start > 0`).
        std::fs::File::options()
            .append(true)
            .open(&r.journal)
            .unwrap()
            .set_modified(SystemTime::now() + Duration::from_secs(2))
            .unwrap();
        assert!(poll_view(&mut r).0, "expected tail reload");

        // `call-old` is still on disk before `chunk.start` and must NOT be retired.
        assert!(r.store.catalog_row(&old_key).is_some());
        assert!(r.store.claude().children.contains_key(&old_key));
        append_old(&r, "after parent touch");
        assert_eq!(poll_view(&mut r), (false, true));
        expected.push("after parent touch");
        assert_old_messages(&r, &expected);

        let replacement = r.journal.with_extension("replacement");
        std::fs::write(&replacement, &body).unwrap();
        std::fs::rename(&replacement, &r.journal).unwrap();
        assert!(
            poll_view(&mut r).0,
            "expected reload after parent replacement"
        );
        append_old(&r, "after parent replacement");
        assert_eq!(poll_view(&mut r), (false, true));
        expected.push("after parent replacement");
        assert_old_messages(&r, &expected);
    }

    #[test]
    fn stale_lazy_child_snapshot_does_not_clobber_follower_tail_updates() {
        use std::io::Write;
        let mut r = cold_rig("");
        let child_id = child_key(&r.key, "call-child");

        // Parent invokes a background Agent (`call-child`), sidecar not yet on disk.
        let mut parent = row_json("user", &r.project, "start");
        let call = json!({
            "type": "assistant",
            "uuid": "44444444-0000-4000-8000-000000000001",
            "cwd": r.project,
            "sessionId": ID,
            "entrypoint": "cli",
            "message": {
                "role": "assistant",
                "id": "44444444-0000-4000-8000-000000000001",
                "content": [{
                    "type": "tool_use",
                    "id": "call-child",
                    "name": "Agent",
                    "input": {"description": "Overlap child"}
                }]
            }
        });
        parent.push_str(&format!("{call}\n"));
        std::fs::write(&r.journal, parent).unwrap();

        // Open live viewer: `call-child` is registered as unloaded.
        r.store.select(&r.key).unwrap();
        assert!(pump_kinds(&mut r.store, &r.rx).0);
        assert!(!r.store.transcript(&child_id).unwrap().is_ready());

        // Opening the child before its sidecar lands registers it as a pending watch
        // on the live follower while keeping the transcript unloaded.
        r.store.select(&child_id).unwrap();
        pump_history(&mut r.store, &r.rx);
        assert!(!r.store.transcript(&child_id).unwrap().is_ready());

        // Sidecar and first child record land on disk.
        let dir = r.journal.with_extension("").join("subagents");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("agent-a0.meta.json"),
            r#"{"toolUseId":"call-child"}"#,
        )
        .unwrap();
        let child_path = dir.join("agent-a0.jsonl");
        std::fs::write(&child_path, child_row(&r, "first child msg")).unwrap();

        // Trigger a second lazy child read that captures only the first record, holding
        // its `Data::ChildLoaded` update before delivery to simulate an overlapping tick.
        r.store.select(&r.key).unwrap();
        r.store.select(&child_id).unwrap();
        let LinkEvent::Claude(stale_loaded) = r.rx.recv_timeout(Duration::from_secs(10)).unwrap()
        else {
            panic!("expected claude update");
        };
        assert!(matches!(stale_loaded.data, Data::ChildLoaded(_)));

        // Meanwhile a second record is appended and the live follower tick discovers
        // the sidecar and streams both records into the store via `Tail::apply`.
        std::fs::OpenOptions::new()
            .append(true)
            .open(&child_path)
            .unwrap()
            .write_all(child_row(&r, "second child msg").as_bytes())
            .unwrap();
        assert_eq!(poll_view(&mut r), (false, true));
        assert_eq!(child_messages(&r), ["first child msg", "second child msg"]);

        // Now deliver the stale `ChildLoaded` snapshot: it must be rejected so neither
        // the live transcript nor the follower's cursor/decoder regresses.
        r.store.claude_event(stale_loaded).unwrap();
        assert_eq!(child_messages(&r), ["first child msg", "second child msg"]);

        // Subsequent child appends must continue streaming cleanly.
        std::fs::OpenOptions::new()
            .append(true)
            .open(&child_path)
            .unwrap()
            .write_all(child_row(&r, "third child msg").as_bytes())
            .unwrap();
        assert_eq!(poll_view(&mut r), (false, true));
        assert_eq!(
            child_messages(&r),
            ["first child msg", "second child msg", "third child msg"]
        );
    }
}
