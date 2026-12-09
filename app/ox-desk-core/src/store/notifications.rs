use super::{Connection, Notification, Route, Store};
use crate::changed::Changed;
use std::io;

impl Store {
    pub fn applied_access(&self, id: Option<&str>) -> Option<crate::runtime::Access> {
        if let Some(remote) = self.remote() {
            return id
                .and_then(|id| remote.access.get(id).copied())
                .or_else(|| id.is_none().then_some(remote.draft_access).flatten());
        }
        if self.is_antigravity() {
            self.antigravity_access(id)
        } else if self.is_opencode() {
            self.opencode_access(id?)
        } else if self.is_session_scoped() {
            self.claude_applied_access(id)
        } else {
            let id = id?;
            self.transcript(id)
                .filter(|t| t.ready || !self.ended_threads.contains(id))
                .and_then(|t| t.access())
        }
    }
    /// The mode to show for this conversation or new draft. Editability is
    /// independent of the mode, and a session has its own resume selection.
    pub fn displayed_access(&self, id: Option<&str>) -> Option<crate::runtime::Access> {
        self.applied_access(id).or_else(|| match id {
            Some(id) => self.claude_resume_access(id),
            None => self.next_access(),
        })
    }
    /// The level this session grants a worker or handoff target. A Codex
    /// thread's comes from its effective settings and may exist for a
    /// configured mode; elsewhere only a confirmed preset grants one.
    pub fn applied_ceiling(&self, id: Option<&str>) -> Option<crate::modes::Level> {
        let runtime = self.profile.route.runtime;
        let preset = |access| crate::modes::Level::of(runtime, access);
        if self.remote().is_some()
            || self.is_session_scoped()
            || self.is_antigravity()
            || self.is_opencode()
        {
            return self.applied_access(id).and_then(preset);
        }
        let t = self.transcript(id?)?;
        // Both come from one reply; a ceiling never outlives its access.
        t.access?;
        t.ceiling
    }
    pub fn use_host_policy(&mut self, policy: crate::host_policy::HostPolicy) {
        let start = policy.starting_level();
        if self.host_start != start {
            self.host_start = start;
            self.changed.mark(Changed::CONNECTION);
        }
        self.review_yolo_resumes = policy == crate::host_policy::HostPolicy::YoloAsksEveryTime;
        if !self.review_yolo_resumes && !self.held_yolo_resumes.is_empty() {
            for id in self.held_yolo_resumes.keys().cloned().collect::<Vec<_>>() {
                self.cancel_held_resume(&id);
            }
        }
    }
    pub fn new_resume_reviews(&mut self) -> Vec<String> {
        self.held_yolo_resumes
            .iter_mut()
            .filter(|(id, _)| {
                self.resume_sends.contains(id.as_str())
                    && self
                        .transcripts
                        .get(id.as_str())
                        .is_some_and(|t| t.ready && t.verified)
            })
            .filter_map(|(id, announced)| (!std::mem::replace(announced, true)).then(|| id.clone()))
            .collect()
    }
    pub fn cancel_held_resume(&mut self, id: &str) {
        self.held_yolo_resumes.remove(id);
        self.resume_sends.remove(id);
        self.resume_senders.remove(id);
        self.resume_commands.remove(id);
    }
    pub fn resume_held(&self, id: &str) -> bool {
        self.held_yolo_resumes.contains_key(id)
    }
    pub fn accept_resume_review(&mut self, id: &str) {
        self.held_yolo_resumes.remove(id);
    }
    pub fn decline_resume_review(&mut self, id: &str) -> io::Result<()> {
        self.cancel_held_resume(id);
        self.held_yolo_resumes.insert(id.into(), false);
        self.changed.transcript(id);
        self.changed.mark(Changed::THREADS);
        Ok(())
    }
    pub fn claude_resume_access(&self, id: &str) -> Option<crate::runtime::Access> {
        self.remote()
            .and_then(|remote| remote.resume_access.get(id).copied())
            .or_else(|| self.requested_resume_access.get(id).copied())
            .or_else(|| self.resume_access.get(id).copied())
    }

    pub fn restore_requested_resume_access(&mut self, id: &str, access: crate::runtime::Access) {
        if crate::runtime::Access::choices(self.profile.route.runtime).contains(&access) {
            self.requested_resume_access.insert(id.into(), access);
            self.changed.transcript(id);
        }
    }

    pub(super) fn routine_resume_access(&self, id: &str) -> Option<crate::runtime::Access> {
        matches!(
            self.resume_senders.get(id),
            Some(crate::surface::Sender::Routine)
        )
        .then(|| self.resume_access.get(id).copied())
        .flatten()
    }
    pub fn choose_resume_access(&mut self, id: &str, mode: crate::runtime::Access) {
        self.resume_access.insert(id.into(), mode);
    }
    pub fn set_host_start(&mut self, level: Option<crate::modes::Level>) {
        self.host_start = level;
    }
    /// The host's default starting mode, if it advertised one. Operators can
    /// still override it per session.
    pub fn starting_default(&self) -> Option<crate::modes::Level> {
        self.host_start
    }
    /// `HostPolicy` starting modes are defaults, not ceilings. Kept for
    /// backwards compatibility with callers expecting an optional ceiling.
    pub fn starting_ceiling(&self) -> Option<crate::modes::Level> {
        None
    }
    pub fn restore_worker_ceiling(&mut self, id: &str, level: crate::modes::Level) {
        self.worker_ceilings.insert(id.into(), level);
    }
    pub(super) fn host_start_access(&self, id: &str) -> Option<crate::runtime::Access> {
        let mut level = self.host_start?;
        if let Some(&cap) = self.worker_ceilings.get(id) {
            level = level.min(cap);
        }
        Some(level.preset(self.profile.route.runtime))
    }
    /// A host default starting mode applies when no explicit mode was chosen.
    /// An explicit operator choice (draft picker or resume selection) always
    /// wins over the host default.
    pub(super) fn starting_access(
        &self,
        default: Option<crate::runtime::Access>,
        chosen: Option<crate::runtime::Access>,
    ) -> Option<crate::runtime::Access> {
        chosen.or(default)
    }
    /// Replace where new sessions read their start mode, for tests and embedders.
    pub fn set_start_mode(
        &mut self,
        source: fn(crate::runtime::Runtime) -> Option<crate::runtime::Access>,
    ) {
        self.start_mode = Some(source);
    }
    /// Read the saved Desktop preferences from `dir` instead of the Desktop
    /// state directory named by the process environment. A host passes the
    /// directory it was configured with.
    pub fn use_preferences_in(&mut self, dir: std::path::PathBuf) {
        self.preferences = Some(dir);
    }
    /// The saved Desktop preferences this store follows.
    pub(crate) fn preferences(&self) -> std::io::Result<crate::desktop_behavior::Snapshot> {
        match &self.preferences {
            Some(dir) => crate::desktop_behavior::read_in(dir),
            None => crate::desktop_behavior::read(),
        }
    }
    /// The start mode for a new session nobody chose a mode for.
    pub(crate) fn start_mode(&self) -> Option<crate::runtime::Access> {
        let runtime = self.profile.route.runtime;
        match (self.start_mode, &self.preferences) {
            (Some(source), _) => source(runtime),
            (None, Some(dir)) => crate::desktop_behavior::start_mode_in(dir, runtime),
            (None, None) => crate::desktop_behavior::start_mode(runtime),
        }
    }
    pub fn next_access(&self) -> Option<crate::codex::access::Access> {
        // The host's published next mode is authoritative, even when its
        // starting bound is not live (an older host): the local clamp must not
        // overwrite it.
        if let Some(remote) = self.remote()
            && let Some(published) = remote.next_access
        {
            return published;
        }
        self.starting_access(
            self.host_start
                .map(|level| level.preset(self.profile.route.runtime)),
            self.next_preset,
        )
        .or_else(|| {
            if self.remote().is_some() {
                None
            } else if self.review_yolo_resumes {
                Some(crate::modes::Level::Yolo.preset(self.profile.route.runtime))
            } else {
                self.start_mode()
            }
        })
    }
    /// An incoming move uses this host's settings and its own optional mode
    /// selection. It must not consume a preset chosen for an unrelated draft.
    pub fn move_start_access(&self, id: Option<&str>) -> Option<crate::runtime::Access> {
        self.starting_access(
            self.host_start
                .map(|level| level.preset(self.profile.route.runtime)),
            id.and_then(|id| self.claude_resume_access(id)),
        )
        .or_else(|| self.start_mode())
    }
    pub fn set_next_access(&mut self, access: crate::codex::access::Access) {
        if !crate::runtime::Access::choices(self.profile.route.runtime).contains(&access)
            && access != crate::runtime::Access::Configured
        {
            return;
        }
        self.next_preset = (access != crate::codex::access::Access::Configured).then_some(access);
    }
    pub fn queued_access(&self, id: &str) -> Option<crate::runtime::Access> {
        if self.remote().is_some() {
            return serde_json::from_value(self.session_mark(id, "queued_access")?.clone()).ok();
        }
        self.queued_access.get(id).copied()
    }

    pub fn can_queue_access(&self, id: &str) -> bool {
        if let Some(remote) = self.remote() {
            return remote.can(id, "queue_access");
        }
        self.state == Connection::Ready
            && self.has_live_session(id)
            && !self.moving_threads.contains(id)
            && !self.in_terminal(id)
            && !self.is_native_live(id)
            && self
                .transcript(id)
                .is_some_and(|t| t.ready && t.verified && t.active_turn().is_some())
            && (!self.is_antigravity() || !self.antigravity_access_choices(id).is_empty())
    }

    pub fn session_access_choices(&self, id: &str) -> Vec<crate::runtime::Access> {
        let runtime = self.profile.route.runtime;
        if runtime == crate::runtime::Runtime::Antigravity {
            if self.remote().is_some() {
                return self.host_access_choices(id).unwrap_or_default().to_vec();
            }
            return self.antigravity_access_choices(id);
        }
        crate::runtime::Access::choices(runtime).to_vec()
    }

    pub fn can_change_access(&self, id: &str) -> bool {
        if let Some(remote) = self.remote() {
            return remote.can(id, "access");
        }
        self.can_queue_access(id) || self.can_apply_access(id)
    }

    pub(super) fn can_apply_access(&self, id: &str) -> bool {
        if self.is_opencode() {
            return self.opencode_can_send(Some(id)) && !self.access_in_flight(id);
        }
        if self.can_configure_saved_antigravity(id) || self.can_configure_saved_codex(id) {
            return true;
        }
        let ready = self.ready_to_send_runtime(Some(id));
        if self.is_antigravity() && self.antigravity_access_choices(id).is_empty() {
            return false;
        }
        (ready
            && (!self.sending(Some(id))
                || (self.resume_held(id) && self.resume_sends.contains(id)))
            || self.can_configure_saved_claude(id))
            && self
                .transcript(id)
                .is_some_and(|t| t.active_turn().is_none())
            && !self
                .asks
                .iter()
                .any(|a| !a.reply_as_message && a.thread.as_deref() == Some(id))
            && !self.access_in_flight(id)
    }

    fn can_configure_saved_codex(&self, id: &str) -> bool {
        self.profile.route.runtime == crate::runtime::Runtime::Codex && self.can_resume_send(id)
    }

    pub(super) fn access_blocks_send(&self, id: &str) -> bool {
        self.access_in_flight(id)
            || (self.queued_access.contains_key(id)
                && self
                    .transcript(id)
                    .is_none_or(|t| t.active_turn().is_none()))
    }

    fn access_in_flight(&self, id: &str) -> bool {
        if self.is_opencode() {
            return self.opencode_changing_access(id);
        }
        self.pending.values().any(
            |(_, request)| matches!(request, super::Pending::Access { thread, .. } if thread == id),
        )
    }

    pub(super) fn flush_access_changes(&mut self) {
        let ready: Vec<_> = self
            .queued_access
            .keys()
            .filter(|id| {
                matches!(self.state, Connection::Closed(_))
                    || !self.has_live_session(id)
                    || self.can_apply_access(id)
            })
            .cloned()
            .collect();
        for id in ready {
            let preset = self.queued_access.remove(&id).expect("queued mode");
            self.changed.transcript(&id);
            let result = if self.state == Connection::Ready && self.has_live_session(&id) {
                self.apply_access(&id, preset)
            } else {
                Err(io::Error::other(
                    "The session closed before its permissions could change.",
                ))
            };
            if let Err(error) = result {
                self.notice = Some(error.to_string());
                self.changed.mark(Changed::NOTICE);
            }
        }
    }

    /// Whether the host advertised choosing the mode of the next conversation.
    /// The scope advertises `access` beside `start`; a local store can always
    /// choose one for its own draft.
    pub fn can_change_next_access(&self) -> bool {
        match self.remote() {
            Some(remote) => remote.scope_caps.iter().any(|cap| cap == "access"),
            None => self.can_send(None),
        }
    }
    pub fn set_access(&mut self, id: &str, preset: crate::codex::access::Access) -> io::Result<()> {
        if self.remote().is_some() {
            return self.forward(crate::actions::Action::SetAccess(id.into(), preset));
        }
        if !self.session_access_choices(id).contains(&preset) {
            return Err(io::Error::other(
                "Permissions cannot be changed to that mode for this thread",
            ));
        }
        if self.can_queue_access(id) {
            if self.applied_access(Some(id)) == Some(preset) {
                self.queued_access.remove(id);
            } else {
                self.queued_access.insert(id.to_owned(), preset);
            }
            self.changed.transcript(id);
            return Ok(());
        }
        if !self.can_apply_access(id) {
            return Err(io::Error::other(
                "Permissions cannot be changed for this thread right now",
            ));
        }
        if self.queued_access.remove(id).is_some() {
            self.changed.transcript(id);
        }
        self.apply_access(id, preset)
    }

    fn apply_access(&mut self, id: &str, preset: crate::runtime::Access) -> io::Result<()> {
        if self.can_configure_saved_codex(id) {
            self.restore_requested_resume_access(id, preset);
            return Ok(());
        }
        if self.is_antigravity() {
            return self.antigravity_set_access(id, preset);
        }
        if self.is_opencode() {
            return self.opencode_dispatch(crate::actions::Action::SetAccess(id.into(), preset));
        }
        if self.is_session_scoped() {
            if self.can_configure_saved_claude(id) {
                self.resume_access.insert(id.into(), preset);
                self.changed.transcript(id);
                return Ok(());
            }
            if self.applied_access(Some(id)) == Some(preset) {
                return Ok(());
            }
            return self.claude_mode(id, preset);
        }
        self.request_codex_access(id, preset, None)
    }

    pub(super) fn request_codex_access(
        &mut self,
        id: &str,
        preset: crate::runtime::Access,
        follow_up: Option<super::compose::Submit>,
    ) -> io::Result<()> {
        self.request(
            crate::codex::request::Call::Access {
                thread: id.into(),
                preset,
            },
            super::Pending::Access {
                thread: id.into(),
                follow_up: follow_up.map(Box::new),
            },
        )
    }
    pub(super) fn notification(&mut self, notice: Notification) -> io::Result<()> {
        match notice {
            Notification::Started(row) => self.observed_row(*row),
            Notification::Status { thread, status } => self.activity_status(&thread, status),
            Notification::Goal {
                thread,
                turn,
                complete,
            } => {
                if let Some(t) = self.transcripts.get_mut(&thread) {
                    t.update_goal(turn, complete);
                }
            }
            Notification::Settings { thread, settings } => {
                let pending_model=self.pending.values().any(|(_,p)|matches!(p,super::Pending::Options(owner,o) if owner==&thread && o.model==settings.model));
                let mismatch = self
                    .expected_alias(&thread)
                    .is_some_and(|model| model != settings.model)
                    && !pending_model;
                if let Some(t) = self.transcripts.get_mut(&thread) {
                    t.model = Some(settings.model.clone());
                    t.tier = settings.service_tier;
                    t.effort = settings.effort;
                    if t.access != Some(settings.permissions.access) {
                        self.changed.mark(Changed::THREADS);
                    }
                    if settings
                        .permissions
                        .ceiling
                        .is_some_and(|level| !level.needs_person())
                    {
                        self.held_yolo_resumes.remove(&thread);
                    }
                    t.access = Some(settings.permissions.access);
                    t.ceiling = settings.permissions.ceiling;
                    if settings.provider != self.profile.provider || mismatch {
                        t.verified = false;
                        t.ready = false;
                        // Its TurnCompleted is dropped while unverified, so the running turn can never clear itself.
                        t.active_turn = None;
                        t.error=Some("Codex changed this thread’s billing route. Reopen it on its current route.".into());
                    }
                    self.changed.transcript(&thread);
                }
            }
            Notification::Tokens { thread, usage, .. } => {
                if let Some(window) = usage.model_context_window.filter(|w| *w > 0) {
                    let model = self.transcripts.get(&thread).and_then(|t| t.model.clone());
                    self.context_windows.push((model, window as u64));
                }
                if let Some(t) = self.transcripts.get_mut(&thread) {
                    t.usage = Some(usage);
                    self.changed.transcript_content(&thread);
                }
            }
            Notification::RateLimits(limits) if self.profile.route == Route::CODEX_SUBSCRIPTION => {
                self.usage.update(limits);
                self.changed.mark(Changed::NOTICE);
            }
            Notification::Diff { thread, turn, diff } => {
                if let Some(t) = self.transcripts.get_mut(&thread) {
                    t.reviews.turn(&turn, false).diff(diff);
                    t.remeasure_turn_end(&turn);
                    self.changed.transcript_content(&thread);
                }
            }
            Notification::FilePatch {
                thread,
                turn,
                item,
                changes,
            } => {
                if let Some(t) = self.transcripts.get_mut(&thread) {
                    t.reviews.turn(&turn, false).files(&item, &changes, false);
                    t.remeasure_turn_end(&turn);
                    self.changed.transcript_content(&thread);
                }
            }
            Notification::Plan {
                thread,
                turn,
                explanation,
                steps,
            } => {
                if let Some(t) = self.transcripts.get_mut(&thread) {
                    let plan = t.reviews.turn(&turn, false);
                    plan.explanation = explanation;
                    plan.steps = steps
                        .into_iter()
                        .map(|s| crate::transcript::review::Step {
                            text: s.step,
                            status: s.status,
                        })
                        .collect();
                    self.changed.transcript_content(&thread);
                }
            }
            Notification::Resolved(id) => {
                let before = self.asks.len();
                self.asks.retain(|a| a.id != id);
                if before != self.asks.len() {
                    self.changed.mark(Changed::ASK);
                }
            }
            Notification::Closed(id) => {
                if self.observe_codex_move_close(&id) {
                    return Ok(());
                }
                if let Some(row) = self.catalog.get_mut(&id) {
                    row.status = None;
                }
                for ask in self
                    .asks
                    .iter()
                    .filter(|a| a.thread.as_ref() == Some(&id) && !a.reply_as_message)
                {
                    self.link
                        .codex()?
                        .reject(ask.id.clone(), -32000, "Thread closed")?;
                }
                self.asks.retain(|a| a.thread.as_ref() != Some(&id));
                if let Some(t) = self.transcripts.get_mut(&id) {
                    t.verified = false;
                    t.ready = false;
                    t.active_turn = None;
                    t.error = Some("Codex closed this thread. Select it to reconnect.".into());
                    self.changed.transcript(&id);
                }
                self.changed.mark(Changed::THREADS | Changed::ASK);
            }
            Notification::Renamed { thread, name } => {
                if let Some(row) = self.catalog.get_mut(&thread) {
                    row.name = name;
                    self.catalog_revision += 1;
                    if self.listing {
                        self.created_while_listing.insert(thread);
                    }
                    self.changed.mark(Changed::THREADS);
                }
            }
            Notification::Archived(id) => {
                self.cancel_held_resume(&id);
                self.archived_threads.insert(id.clone());
                self.catalog.remove(&id);
                self.catalog_revision += 1;
                if self.selected() == Some(&id) {
                    self.new_session();
                }
                self.changed.mark(Changed::THREADS);
            }
            Notification::Account { auth_mode }
                if self.profile.route == Route::CODEX_SUBSCRIPTION =>
            {
                let signed_in =
                    matches!(auth_mode.as_deref(), Some("chatgpt" | "chatgptAuthTokens"));
                let request = match self.state {
                    Connection::Ready if signed_in => Some(super::Pending::RefreshAccount),
                    Connection::Ready => Some(super::Pending::Account),
                    Connection::SignInRequired if signed_in => Some(super::Pending::Account),
                    _ => None,
                };
                if let Some(request) = request
                    && !self.pending.values().any(|(_, p)| {
                        matches!(p, super::Pending::Account | super::Pending::RefreshAccount)
                    })
                {
                    // A notification is a hint. Only account/read can authorize subscription usage.
                    self.request(crate::codex::request::Call::Account, request)?;
                }
            }
            Notification::Error {
                thread,
                message,
                will_retry: false,
                ..
            } => {
                if let Some(t) = self.transcripts.get_mut(&thread) {
                    t.error = Some(message);
                    self.changed.transcript(&thread);
                }
            }
            _ => (),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex::{
        frame::{Frame, RequestId},
        reply::Reply,
    };
    use crate::links::codex::{Launch, Link, LinkEvent};
    use crate::store::{Pending, Profile};
    use serde_json::json;

    #[test]
    fn subscription_login_hint_waits_for_a_verified_account_and_coalesces_refreshes() {
        let project = std::env::temp_dir();
        let link = Link::spawn(
            Launch {
                executable: "/bin/cat".into(),
                arguments: vec![],
                directory: project.clone(),
                path: "/usr/bin:/bin".into(),
            },
            |_| {},
        )
        .unwrap();
        let mut store = Store::open(
            Profile {
                project,
                route: Route::CODEX_SUBSCRIPTION,
                provider: "openai".into(),
            },
            link,
        )
        .unwrap();
        store.state = Connection::SignInRequired;
        let notification = || Notification::Account {
            auth_mode: Some("chatgpt".into()),
        };
        let pending = |s: &Store| -> Vec<i64> {
            s.pending
                .iter()
                .filter_map(|(id, (_, p))| matches!(p, Pending::Account).then_some(*id))
                .collect()
        };
        for (kind, ready) in [("apiKey", false), ("chatgpt", true)] {
            store.notification(notification()).unwrap();
            store.notification(notification()).unwrap();
            let requests = pending(&store);
            assert_eq!(requests.len(), 1);
            assert_eq!(store.state(), &Connection::SignInRequired);
            let reply = serde_json::from_value(json!({"account":{"type":kind}})).unwrap();
            store.apply(LinkEvent::Frame(Frame::Reply {
                id: RequestId::Number(requests[0]),
                result: Ok(Reply::Account(reply)),
            }));
            assert_eq!(store.state() == &Connection::Ready, ready);
        }
        store.notification(notification()).unwrap();
        let id = store
            .pending
            .iter()
            .find_map(|(id, (_, p))| matches!(p, Pending::RefreshAccount).then_some(*id))
            .unwrap();
        store.apply(LinkEvent::Frame(Frame::Reply {
            id: RequestId::Number(id),
            result: Ok(Reply::Account(
                serde_json::from_value(
                    json!({"account":{"type":"chatgpt","email":"second@example.invalid"}}),
                )
                .unwrap(),
            )),
        }));
        assert_eq!(store.state(), &Connection::Ready);
        store.profile.route = Route::codex_api("vendor/model".into());
        store.state = Connection::SignInRequired;
        store.notification(notification()).unwrap();
        assert!(pending(&store).is_empty());
    }

    /// The host reads a source's worker ceiling from the store. Configured
    /// stock settings verify one; a user-defined profile never does.
    #[test]
    fn a_codex_thread_ceiling_follows_its_effective_settings() {
        use crate::codex::{access::Permissions, notice::EffectiveSettings};
        use crate::modes::Level;
        use crate::runtime::Access;
        let project = std::env::temp_dir();
        let link = Link::spawn(
            Launch {
                executable: "/bin/cat".into(),
                arguments: vec![],
                directory: project.clone(),
                path: "/usr/bin:/bin".into(),
            },
            |_| {},
        )
        .unwrap();
        let mut store = Store::open(
            Profile {
                project,
                route: Route::CODEX_SUBSCRIPTION,
                provider: "openai".into(),
            },
            link,
        )
        .unwrap();
        store.state = Connection::Ready;
        store.edit(None, "Start".into());
        store.submit(None).unwrap();
        // thread/start of `sandbox_mode = "danger-full-access"` with the desktop's on-request.
        let opened = serde_json::from_value(json!({
            "thread":{"id":"thread","modelProvider":"openai","cwd":std::env::temp_dir()},
            "modelProvider":"openai","model":"stock-model",
            "sandbox":{"type":"dangerFullAccess"},"approvalPolicy":"on-request",
            "approvalsReviewer":"user","activePermissionProfile":null
        }))
        .unwrap();
        store.apply(LinkEvent::Frame(Frame::Reply {
            id: RequestId::Number(store.seq),
            result: Ok(Reply::Opened(opened)),
        }));
        let facts = |s: &Store| {
            (
                s.applied_access(Some("thread")),
                s.applied_ceiling(Some("thread")),
            )
        };
        assert_eq!(
            facts(&store),
            (Some(Access::Configured), Some(Level::Classifier))
        );
        let settings = |value: serde_json::Value| Notification::Settings {
            thread: "thread".into(),
            settings: EffectiveSettings {
                permissions: Permissions::effective(&value),
                model: "stock-model".into(),
                provider: "openai".into(),
                effort: None,
                service_tier: None,
            },
        };
        // thread/settings/updated after `permissions = "ci"`, a profile that denies /home.
        store
            .notification(settings(json!({
                "sandboxPolicy":{"type":"readOnly","networkAccess":false},
                "approvalPolicy":"on-request","approvalsReviewer":"user",
                "activePermissionProfile":{"id":"ci","extends":null}
            })))
            .unwrap();
        assert_eq!(facts(&store), (Some(Access::Configured), None));
        // An explicit preset again.
        store
            .notification(settings(json!({
                "sandboxPolicy":{"type":"workspaceWrite","writableRoots":[],"networkAccess":false,
                                 "excludeTmpdirEnvVar":false,"excludeSlashTmp":false},
                "approvalPolicy":"on-request","approvalsReviewer":"auto_review",
                "activePermissionProfile":null
            })))
            .unwrap();
        assert_eq!(
            facts(&store),
            (Some(Access::AutoReview), Some(Level::Classifier))
        );
        assert_eq!(store.applied_ceiling(Some("other")), None);
    }
}
