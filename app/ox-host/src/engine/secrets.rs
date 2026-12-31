//! Operator-mediated `request_ox_secret` broker for hosted sessions.
//!
//! Security boundary (`SECURITY.md`):
//! - Raw secret values NEVER enter model context, MCP tool outputs, transcripts,
//!   logs, error messages, action journals, receipts, or durable JSON state.
//! - Submitted secrets are written strictly to an owner-only `0600` regular file
//!   (`O_CREAT | O_EXCL | O_NOFOLLOW`) inside a `0700` host-private directory,
//!   and the in-memory `SecretString` buffer is zeroized immediately after writing.
//! - Every `0600` secret file is overwritten with zeros and unlinked when its TTL
//!   expires, when the owning session/worker ends, when the route closes, or when
//!   `Engine` drops (plus any leftover files from a previous `SIGKILL` are wiped on
//!   startup).
use super::*;
use ox_desk_core::{
    asks::{
        DEFAULT_SECRET_TTL_SECONDS, MAX_SECRET_BYTES, SECRET_REQUEST_PREFIX, SecretPrompt,
        SecretString, valid_secret_env_var,
    },
    host_protocol::AskView,
    runtime::RequestId,
};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) const OPERATOR_SECRET_WAIT: Duration = Duration::from_secs(105);
const MAX_LABEL_CHARS: usize = 120;
const MAX_PURPOSE_CHARS: usize = 500;
const VAULT_DIR_NAME: &str = "secrets-tmp";

pub(crate) fn request_id(job: u64) -> RequestId {
    RequestId::Text(format!("{SECRET_REQUEST_PREFIX}{job}"))
}

pub(crate) fn job_of(id: &RequestId) -> Option<u64> {
    match id {
        RequestId::Text(t) => t.strip_prefix(SECRET_REQUEST_PREFIX)?.parse().ok(),
        RequestId::Number(_) => None,
    }
}

pub(crate) fn is_request(ask: &AskView) -> bool {
    job_of(&ask.id).is_some()
}

/// Project a secret ask for a legacy client that did not declare `secret_request`,
/// offering only a clean `Decline` button so the secret never travels over `Action`.
pub(crate) fn project_ask_for_legacy_client(ask: &mut AskView) {
    if let Some(prompt) = ask.secret.take() {
        let mut detail = prompt.purpose;
        if let Some(env_var) = prompt.env_var {
            if !detail.is_empty() {
                detail.push('\n');
            }
            detail.push_str(&format!("Environment hint: {env_var}"));
        }
        if !detail.is_empty() {
            detail.push('\n');
        }
        detail.push_str(
            "Update OX Desktop or OX Mobile to provide this secret securely, or decline here.",
        );
        ask.detail = detail;
        ask.choices = vec!["Decline".into()];
        ask.choice_details = vec![Some("Decline this secret request.".into())];
    }
}

struct ActiveSecret {
    handle: String,
    path: PathBuf,
    scope: Scope,
    session: String,
    expires_at: Option<Instant>,
}

/// In-memory vault owning the `0700` host-private temp directory and tracking
/// active `0600` secret files without persisting any state to disk.
pub(crate) struct SecretVault {
    dir: PathBuf,
    active: Vec<ActiveSecret>,
}

fn current_uid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and reads the effective UID.
    unsafe { libc::geteuid() }
}

/// Overwrite a `0600` regular file with zeros (without following symlinks) and unlink it.
pub(crate) fn scrub_and_unlink(path: &Path) {
    if let Ok(mut file) = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        && let Ok(meta) = file.metadata()
        && meta.is_file()
        && meta.uid() == current_uid()
    {
        let mut remaining = meta.len();
        let zeros = [0u8; 4096];
        while remaining > 0 {
            let chunk = (remaining as usize).min(zeros.len());
            if file.write_all(&zeros[..chunk]).is_err() {
                break;
            }
            remaining -= chunk as u64;
        }
        let _ = file.sync_data();
    }
    let _ = fs::remove_file(path);
}

fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Host secret directory must not be a symbolic link or non-directory",
        ));
    }
    if meta.uid() != current_uid() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Host secret directory is not owned by the current user",
        ));
    }
    if meta.mode() & 0o777 != 0o700 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        let recheck = fs::symlink_metadata(dir)?;
        if !recheck.is_dir() || recheck.uid() != current_uid() || recheck.mode() & 0o777 != 0o700 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Host secret directory permissions could not be secured to 0700",
            ));
        }
    }
    Ok(())
}

impl SecretVault {
    pub(crate) fn open(host_dir: &Path) -> io::Result<Self> {
        let dir = host_dir.join(VAULT_DIR_NAME);
        ensure_private_dir(&dir)?;
        // Scrub any leftover secret files from an earlier host killed with SIGKILL.
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                scrub_and_unlink(&entry.path());
            }
        }
        Ok(Self {
            dir,
            active: Vec::new(),
        })
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        self.active.iter().filter_map(|s| s.expires_at).min()
    }

    pub(crate) fn expire(&mut self, now: Instant) {
        let mut idx = 0;
        while idx < self.active.len() {
            if self.active[idx].expires_at.is_some_and(|at| at <= now) {
                let expired = self.active.swap_remove(idx);
                scrub_and_unlink(&expired.path);
            } else {
                idx += 1;
            }
        }
    }

    pub(crate) fn revoke_session(&mut self, scope: &Scope, session: &str) {
        let mut idx = 0;
        while idx < self.active.len() {
            if &self.active[idx].scope == scope && self.active[idx].session == session {
                let removed = self.active.swap_remove(idx);
                scrub_and_unlink(&removed.path);
            } else {
                idx += 1;
            }
        }
    }

    pub(crate) fn revoke_scope(&mut self, scope: &Scope) {
        let mut idx = 0;
        while idx < self.active.len() {
            if &self.active[idx].scope == scope {
                let removed = self.active.swap_remove(idx);
                scrub_and_unlink(&removed.path);
            } else {
                idx += 1;
            }
        }
    }

    #[allow(dead_code)]
    pub(crate) fn revoke_handle(&mut self, handle: &str) -> bool {
        if let Some(pos) = self.active.iter().position(|s| s.handle == handle) {
            let removed = self.active.swap_remove(pos);
            scrub_and_unlink(&removed.path);
            true
        } else {
            false
        }
    }

    pub(crate) fn clear_all(&mut self) {
        for entry in self.active.drain(..) {
            scrub_and_unlink(&entry.path);
        }
    }

    pub(crate) fn store_secret(
        &mut self,
        scope: Scope,
        session: String,
        secret: &mut SecretString,
        ttl_seconds: u64,
        now: Instant,
    ) -> io::Result<(String, PathBuf)> {
        if secret.is_empty() || secret.len() > MAX_SECRET_BYTES {
            secret.zeroize();
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Enter a secret of 1 B to 64 KiB.",
            ));
        }
        if let Err(err) = ensure_private_dir(&self.dir) {
            secret.zeroize();
            return Err(err);
        }
        let mut rand_bytes = [0u8; 16];
        if let Err(err) = getrandom::fill(&mut rand_bytes) {
            secret.zeroize();
            return Err(io::Error::other(err));
        }
        let handle = format!("sec_{}", hex::encode(rand_bytes));
        let path = self.dir.join(&handle);
        let write_res = (|| -> io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&path)?;
            let meta = file.metadata()?;
            if !meta.is_file()
                || meta.uid() != current_uid()
                || meta.mode() & 0o777 != 0o600
                || meta.nlink() != 1
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Secret file failed regular-file 0600 ownership verification",
                ));
            }
            file.write_all(secret.as_bytes())?;
            file.sync_data()
        })();
        // Always zeroize the in-memory secret buffer immediately after writing!
        secret.zeroize();
        if let Err(err) = write_res {
            scrub_and_unlink(&path);
            return Err(err);
        }
        let expires_at = (ttl_seconds > 0).then(|| {
            now.checked_add(Duration::from_secs(ttl_seconds))
                .unwrap_or_else(|| now + Duration::from_secs(365 * 86_400))
        });
        self.active.push(ActiveSecret {
            handle: handle.clone(),
            path: path.clone(),
            scope,
            session,
            expires_at,
        });
        Ok((handle, path))
    }
}

impl Drop for SecretVault {
    fn drop(&mut self) {
        self.clear_all();
        let _ = fs::remove_dir(&self.dir);
    }
}

pub(super) struct SecretAsk {
    scope: Scope,
    session: String,
    prompt: SecretPrompt,
    view: AskView,
    reply: Replier,
    until: Instant,
}

impl SecretAsk {
    pub(super) fn scope(&self) -> &Scope {
        &self.scope
    }

    pub(super) fn session(&self) -> &str {
        &self.session
    }

    pub(super) fn view(&self) -> AskView {
        self.view.clone()
    }
}

fn validate_secret_prompt(
    label: String,
    purpose: String,
    env_var: Option<String>,
    ttl_seconds: Option<u64>,
) -> Result<SecretPrompt, String> {
    let label = label.trim().to_owned();
    if label.is_empty()
        || label.chars().count() > MAX_LABEL_CHARS
        || label.chars().any(char::is_control)
    {
        return Err(format!(
            "Provide a non-empty secret label of up to {MAX_LABEL_CHARS} characters without control characters."
        ));
    }
    let purpose = purpose.trim().to_owned();
    if purpose.is_empty()
        || purpose.chars().count() > MAX_PURPOSE_CHARS
        || purpose.chars().any(char::is_control)
    {
        return Err(format!(
            "Provide a non-empty secret purpose of up to {MAX_PURPOSE_CHARS} characters without control characters."
        ));
    }
    let env_var = match env_var {
        Some(raw) => {
            let trimmed = raw.trim().to_owned();
            if trimmed.is_empty() {
                None
            } else if !valid_secret_env_var(&trimmed) {
                return Err(
                    "env_var must use only uppercase ASCII letters, digits, and underscores ([A-Z0-9_]+)."
                        .into(),
                );
            } else {
                Some(trimmed)
            }
        }
        None => None,
    };
    Ok(SecretPrompt {
        label,
        purpose,
        env_var,
        ttl_seconds: ttl_seconds.unwrap_or(DEFAULT_SECRET_TTL_SECONDS),
    })
}

impl Engine {
    pub(super) fn secret_deadline(&self) -> Option<Instant> {
        let ask_deadline = self.secret_asks.values().map(|a| a.until).min();
        match (ask_deadline, self.secret_vault.next_deadline()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    pub(super) fn expire_secrets(&mut self, now: Instant) -> io::Result<()> {
        self.secret_vault.expire(now);
        let expired_jobs: Vec<u64> = self
            .secret_asks
            .iter()
            .filter_map(|(&job, ask)| (ask.until <= now).then_some(job))
            .collect();
        let mut affected = HashSet::new();
        for job in expired_jobs {
            if let Some(ask) = self.secret_asks.remove(&job) {
                affected.insert(ask.scope.clone());
                self.answer(ask.reply, Ok(json!({"status": "declined"})))?;
            }
        }
        for scope in affected {
            if self.running.contains_key(&scope) {
                self.process(&scope, vec![], true)?;
            }
        }
        Ok(())
    }

    pub(super) fn request_secret(
        &mut self,
        caller: &Caller,
        label: String,
        purpose: String,
        env_var: Option<String>,
        ttl_seconds: Option<u64>,
        reply: Replier,
    ) -> io::Result<()> {
        if self.draining.is_some() || self.update_reserved() {
            return self.answer(reply, Err(crate::handover::REFUSAL.into()));
        }
        if matches!(caller, Caller::Linked { .. }) {
            return self.answer(
                reply,
                Err("Request secrets from the parent OX host session.".into()),
            );
        }
        let prompt = match validate_secret_prompt(label, purpose, env_var, ttl_seconds) {
            Ok(prompt) => prompt,
            Err(error) => return self.answer(reply, Err(error)),
        };
        let (scope, session) = match caller {
            Caller::Hosted { scope, hint, .. } => {
                let Some(live) = self.running.get(scope) else {
                    return self.answer(
                        reply,
                        Err("This OX helper's route is not open on the session host.".into()),
                    );
                };
                match crate::policy::single_parent(&live.store, hint.as_deref()) {
                    Ok(session) => (scope.clone(), session),
                    Err(error) => return self.answer(reply, Err(error)),
                }
            }
            Caller::Operator { scope, parent, .. } => (scope.clone(), parent.clone()),
            Caller::External(_) | Caller::Linked { .. } => {
                return self.answer(
                    reply,
                    Err("Secret requests require a hosted OX session so you can enter the secret in OX Desktop or OX Mobile.".into()),
                );
            }
        };
        let job = match self.new_job_id() {
            Ok(job) => job,
            Err(error) => return self.answer(reply, Err(error)),
        };
        let view = AskView {
            changes: Vec::new(),
            command: None,
            id: request_id(job),
            token: String::new(),
            thread: Some(session.clone()),
            turn: None,
            item: None,
            title: prompt.label.clone(),
            detail: prompt.purpose.clone(),
            choices: Vec::new(),
            choice_details: Vec::new(),
            questions: Vec::new(),
            held_for_parent: false,
            lock_screen: None,
            secret: Some(prompt.clone()),
        };
        self.secret_asks.insert(
            job,
            SecretAsk {
                scope: scope.clone(),
                session,
                prompt,
                view,
                reply,
                until: Instant::now() + OPERATOR_SECRET_WAIT,
            },
        );
        self.process(&scope, vec![], true)
    }

    pub(super) fn submit_secret(
        &mut self,
        client_id: u64,
        key: String,
        scope: Scope,
        request: RequestId,
        approval: String,
        mut secret: SecretString,
    ) -> io::Result<()> {
        if key.is_empty() || key.len() > 256 {
            secret.zeroize();
            return Err(io::Error::other("Invalid secret submission ID"));
        }
        let fail = |message: String| Server::Error {
            id: Some(key.clone()),
            message,
        };
        let scope = match self.existing_or_canonical_scope(scope) {
            Ok(s) => s,
            Err(e) => {
                secret.zeroize();
                return self.reply(client_id, fail(e.to_string()));
            }
        };
        let subscribed = self.clients[&client_id].subscription.as_ref();
        if !matches!(subscribed, Some(Some(s)) if s == &scope) && !matches!(subscribed, Some(None))
        {
            secret.zeroize();
            return self.reply(
                client_id,
                fail("Subscribe to the target scope before answering a secret request".into()),
            );
        }
        let Some(live) = self.running.get(&scope) else {
            secret.zeroize();
            return self.reply(
                client_id,
                fail(
                    "Open this project and billing route before answering a secret request".into(),
                ),
            );
        };
        if approval.is_empty() || live.tokens.get(&request) != Some(&approval) {
            secret.zeroize();
            return self.reply(
                client_id,
                fail("Secret request was already resolved or belongs to an earlier session".into()),
            );
        }
        let Some(job) = job_of(&request) else {
            secret.zeroize();
            return self.reply(client_id, fail("Unknown secret request identifier.".into()));
        };
        if self
            .secret_asks
            .get(&job)
            .is_none_or(|ask| ask.scope != scope)
        {
            secret.zeroize();
            return self.reply(
                client_id,
                fail("This secret request is no longer active.".into()),
            );
        }
        if secret.is_empty() || secret.len() > MAX_SECRET_BYTES {
            secret.zeroize();
            return self.reply(
                client_id,
                fail("Enter a non-empty secret of up to 64 KiB.".into()),
            );
        }
        let (session, ttl_seconds, env_hint) = {
            let ask = &self.secret_asks[&job];
            (
                ask.session.clone(),
                ask.prompt.ttl_seconds,
                ask.prompt.env_var.clone(),
            )
        };
        let (handle, path) = match self.secret_vault.store_secret(
            scope.clone(),
            session,
            &mut secret,
            ttl_seconds,
            Instant::now(),
        ) {
            Ok(stored) => stored,
            Err(err) => return self.reply(client_id, fail(err.to_string())),
        };
        let ask = self.secret_asks.remove(&job).expect("verified secret ask");
        self.process(&scope, vec![], true)?;
        self.answer(
            ask.reply,
            Ok(json!({
                "status": "provided",
                "handle": handle,
                "path": path.display().to_string(),
                "env_hint": env_hint,
            })),
        )?;
        self.reply(client_id, Server::Ack { id: key })
    }

    pub(super) fn decline_secret(
        &mut self,
        client_id: u64,
        key: String,
        scope: Scope,
        request: RequestId,
        approval: String,
    ) -> io::Result<()> {
        if key.is_empty() || key.len() > 256 {
            return Err(io::Error::other("Invalid secret decline ID"));
        }
        let fail = |message: String| Server::Error {
            id: Some(key.clone()),
            message,
        };
        let scope = match self.existing_or_canonical_scope(scope) {
            Ok(s) => s,
            Err(e) => return self.reply(client_id, fail(e.to_string())),
        };
        let subscribed = self.clients[&client_id].subscription.as_ref();
        if !matches!(subscribed, Some(Some(s)) if s == &scope) && !matches!(subscribed, Some(None))
        {
            return self.reply(
                client_id,
                fail("Subscribe to the target scope before answering a secret request".into()),
            );
        }
        let Some(live) = self.running.get(&scope) else {
            return self.reply(
                client_id,
                fail(
                    "Open this project and billing route before answering a secret request".into(),
                ),
            );
        };
        if approval.is_empty() || live.tokens.get(&request) != Some(&approval) {
            return self.reply(
                client_id,
                fail("Secret request was already resolved or belongs to an earlier session".into()),
            );
        }
        if let Err(err) = self.resolve_secret_declined(&scope, &request) {
            return self.reply(client_id, fail(err.to_string()));
        }
        self.reply(client_id, Server::Ack { id: key })
    }

    /// Resolve a legacy `Action::AnswerAsk` decline on a secret request cleanly.
    pub(super) fn answer_secret_legacy_decline(
        &mut self,
        scope: &Scope,
        request: &RequestId,
    ) -> io::Result<()> {
        self.resolve_secret_declined(scope, request)
    }

    fn resolve_secret_declined(&mut self, scope: &Scope, request: &RequestId) -> io::Result<()> {
        let Some(job) = job_of(request) else {
            return Err(io::Error::other("Unknown secret request identifier."));
        };
        if self
            .secret_asks
            .get(&job)
            .is_none_or(|ask| &ask.scope != scope)
        {
            return Err(io::Error::other("This secret request is no longer active."));
        }
        let ask = self.secret_asks.remove(&job).expect("verified secret ask");
        self.process(scope, vec![], true)?;
        self.answer(ask.reply, Ok(json!({"status": "declined"})))
    }

    /// Decline any pending secret asks for `session` when its turn is stopped.
    pub(super) fn cancel_pending_secrets(
        &mut self,
        scope: &Scope,
        session: &str,
    ) -> io::Result<()> {
        let jobs: Vec<u64> = self
            .secret_asks
            .iter()
            .filter_map(|(&job, ask)| {
                (&ask.scope == scope && ask.session() == session).then_some(job)
            })
            .collect();
        for job in jobs {
            if let Some(ask) = self.secret_asks.remove(&job) {
                self.answer(ask.reply, Ok(json!({"status": "declined"})))?;
            }
        }
        Ok(())
    }

    /// Decline pending secret asks and overwrite + unlink all `0600` temp files
    /// owned by `(scope, session)` when the session or worker ends.
    pub(super) fn revoke_session_secrets(
        &mut self,
        scope: &Scope,
        session: &str,
    ) -> io::Result<()> {
        self.cancel_pending_secrets(scope, session)?;
        self.secret_vault.revoke_session(scope, session);
        Ok(())
    }

    /// Decline pending secret asks and overwrite + unlink all `0600` temp files
    /// in `scope` when an idle or stopped route closes.
    pub(super) fn revoke_scope_secrets(&mut self, scope: &Scope) -> io::Result<()> {
        let jobs: Vec<u64> = self
            .secret_asks
            .iter()
            .filter_map(|(&job, ask)| (&ask.scope == scope).then_some(job))
            .collect();
        for job in jobs {
            if let Some(ask) = self.secret_asks.remove(&job) {
                self.answer(ask.reply, Ok(json!({"status": "declined"})))?;
            }
        }
        self.secret_vault.revoke_scope(scope);
        Ok(())
    }

    /// Retire all pending secret asks and scrub all `0600` temp files before a
    /// forced host stop or handover.
    pub(super) fn retire_all_secrets_for_handover(&mut self) -> io::Result<()> {
        let pending: Vec<SecretAsk> = std::mem::take(&mut self.secret_asks)
            .into_values()
            .collect();
        for ask in pending {
            let _ = self.answer(ask.reply, Ok(json!({"status": "declined"})));
        }
        self.secret_vault.clear_all();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::{
        inbox::Inbox,
        origin::ParentCall,
        runtime::{Billing, Route, Runtime},
    };
    use std::os::unix::net::UnixStream;

    fn fixture_config(root: &Path) -> crate::runtime::RuntimeConfig {
        crate::runtime::RuntimeConfig {
            ox: "/usr/bin/false".into(),
            path: "/bin".into(),
            desktop: root.into(),
            home: None,
            codex_home: None,
            stock_clients: None,
        }
    }

    fn test_scope(project: &Path) -> Scope {
        Scope {
            project: project.to_path_buf(),
            route: Route {
                runtime: Runtime::Codex,
                billing: Billing::Subscription,
            },
        }
    }

    fn seed_live_session(engine: &mut Engine, scope: &Scope, session: &str) {
        use ox_desk_core::{
            codex::{frame::Frame, reply::Reply},
            links::LinkEvent,
        };
        let link = ox_desk_core::links::codex::Link::from_command(
            std::process::Command::new("/bin/cat"),
            |_| {},
        )
        .unwrap();
        let mut store = ox_desk_core::store::Store::open(
            ox_desk_core::store::Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: "openai".into(),
            },
            link,
        )
        .unwrap();
        store.apply(LinkEvent::Frame(Frame::Reply {
            id: RequestId::Number(1),
            result: Ok(Reply::Acknowledged),
        }));
        store.apply(LinkEvent::Frame(Frame::Reply {
            id: RequestId::Number(2),
            result: Ok(Reply::Account(
                serde_json::from_value(json!({"account": {"type": "chatgpt"}})).unwrap(),
            )),
        }));
        store
            .dispatch(Action::SendText(None, "Start".into()))
            .unwrap();
        let opened_json = json!({
            "thread": {"id": session, "modelProvider": "openai", "cwd": scope.project, "name": "Lead"},
            "modelProvider": "openai",
            "model": "stock-model",
            "sandbox": {"type": "dangerFullAccess"},
            "approvalPolicy": "on-request",
            "approvalsReviewer": "user",
            "activePermissionProfile": null
        });
        for seq in 3..=10 {
            if store.transcript(session).is_some() {
                break;
            }
            store.apply(LinkEvent::Frame(Frame::Reply {
                id: RequestId::Number(seq),
                result: Ok(Reply::Opened(
                    serde_json::from_value(opened_json.clone()).unwrap(),
                )),
            }));
        }
        let started = json!({
            "method": "turn/started",
            "params": {"threadId": session, "turn": {"id": "turn-1", "status": "inProgress"}}
        });
        store.apply(LinkEvent::Frame(
            Frame::decode(&serde_json::to_vec(&started).unwrap(), |_| None).unwrap(),
        ));
        assert_eq!(
            store.transcript(session).unwrap().active_turn(),
            Some("turn-1")
        );
        let state = store.host_snapshot(scope);
        engine.running.insert(
            scope.clone(),
            Live {
                generation: 1,
                inbox: Inbox::new(|| {}),
                store,
                state,
                schema_started: false,
                recovered: Vec::new(),
                tokens: HashMap::new(),
                launching: None,
                confirming: None,
                opening: None,
                awaiting_input: HashMap::new(),
                terminal: None,
                held_handoff: None,
                fork_origin: None,
                tracker: crate::engine::Tracker::new(),
            },
        );
    }

    fn attach_test_client(engine: &mut Engine, client_id: u64, scope: &Scope) -> UnixStream {
        let (client_sock, host_sock) = UnixStream::pair().unwrap();
        client_sock
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let (writer, rx) = std::sync::mpsc::sync_channel(64);
        std::thread::spawn(move || {
            let mut sock = host_sock;
            for pkt in rx {
                let pkt: crate::transport::Packet = pkt;
                if sock.write_all(&pkt).is_err() {
                    break;
                }
            }
        });
        let peer = crate::transport::Peer::for_test(
            Some(std::collections::BTreeSet::from([
                wire::SECRET_REQUEST_CAPABILITY.to_owned(),
            ])),
            writer,
        );
        engine.clients.insert(
            client_id,
            ClientState {
                update_lease: None,
                peer,
                version: Some(wire::VERSION),
                prepared: None,
                subscription: Some(Some(scope.clone())),
                catalog: false,
                watch_resources: false,
                terminal: false,
                surface: None,
            },
        );
        client_sock
    }

    #[test]
    fn secret_string_debug_is_redacted_and_zeroize_wipes_bytes() {
        let raw = "sk_test_SUPER_SECRET_VALUE_999";
        let mut s = SecretString::new(raw);
        assert_eq!(format!("{s:?}"), "\"[REDACTED]\"");
        assert!(!format!("{s:?}").contains("sk_test"));
        s.zeroize();
        assert!(s.is_empty());
        assert_eq!(s.as_bytes(), b"");
    }

    #[test]
    fn vault_enforces_0700_dir_0600_regular_file_nofollow_ttl_and_zero_scrub_on_drop() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let scope = test_scope(&root);
        let now = Instant::now();
        let secret_bytes = b"whsec_live_ultra_sensitive_secret_payload_123456";

        let path_for_drop_check = {
            let mut vault = SecretVault::open(&root).unwrap();
            let dir_meta = fs::symlink_metadata(root.join(VAULT_DIR_NAME)).unwrap();
            assert!(dir_meta.is_dir());
            assert_eq!(dir_meta.mode() & 0o777, 0o700);

            // Short-TTL secret expires and is unlinked.
            let mut short = SecretString::new(std::str::from_utf8(secret_bytes).unwrap());
            let (_, short_path) = vault
                .store_secret(scope.clone(), "s1".into(), &mut short, 5, now)
                .unwrap();
            assert!(
                short.is_empty(),
                "store_secret must zeroize in-memory buffer immediately"
            );
            let file_meta = fs::symlink_metadata(&short_path).unwrap();
            assert!(file_meta.is_file());
            assert_eq!(file_meta.mode() & 0o777, 0o600);
            assert_eq!(fs::read(&short_path).unwrap(), secret_bytes);

            // Hardlink to verify in-place zero-overwrite before unlink!
            let mirror = root.join("hardlink-probe");
            fs::hard_link(&short_path, &mirror).unwrap();
            vault.expire(now + Duration::from_secs(6));
            assert!(!short_path.exists());
            assert_eq!(
                fs::read(&mirror).unwrap(),
                vec![0u8; secret_bytes.len()],
                "file contents must be overwritten with zeros before unlink"
            );
            fs::remove_file(&mirror).unwrap();

            // Session-lifetime secret (`ttl_seconds = 0`) survives `expire` and scrubs on `Drop`.
            let mut session_sec = SecretString::new("rk_live_session_bound_secret");
            let (_, keep_path) = vault
                .store_secret(scope.clone(), "s1".into(), &mut session_sec, 0, now)
                .unwrap();
            vault.expire(now + Duration::from_secs(86_400));
            assert!(keep_path.exists());
            keep_path
        };
        assert!(
            !path_for_drop_check.exists(),
            "dropping SecretVault must scrub and unlink all remaining 0600 files"
        );
    }

    #[test]
    fn engine_provides_and_declines_secrets_without_leaking_to_ledger_or_allowing_agent_self_answer()
     {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        let project = project.canonicalize().unwrap();
        let scope = test_scope(&project);

        let (tx, _rx) = std::sync::mpsc::sync_channel(64);
        let mut engine = Engine::open(fixture_config(&root), &root, tx).unwrap();
        seed_live_session(&mut engine, &scope, "lead-1");
        let _client_sock = attach_test_client(&mut engine, 7, &scope);

        let caller = Caller::Hosted {
            scope: scope.clone(),
            hint: Some("lead-1".into()),
            launch: "launch-1".into(),
        };

        // 1. Invalid env_var is rejected immediately.
        let (bad_tx, bad_rx) = std::sync::mpsc::sync_channel(1);
        engine
            .request_secret(
                &caller,
                "Stripe key".into(),
                "Run integration check".into(),
                Some("stripe_lowercase".into()),
                Some(300),
                Replier::Channel(bad_tx),
            )
            .unwrap();
        assert!(bad_rx.recv().unwrap().is_err());

        // 2. Valid request raises masked secret ask, blocks replacement/idle update, and refuses agent self-answer.
        let (mcp_tx, mcp_rx) = std::sync::mpsc::sync_channel(1);
        engine
            .request_secret(
                &caller,
                "Stripe test API key".into(),
                "Verify webhook signature check".into(),
                Some("STRIPE_API_KEY".into()),
                Some(300),
                Replier::Channel(mcp_tx),
            )
            .unwrap();
        assert!(!engine.settled_for_replacement());
        assert!(
            engine
                .work_blockers()
                .unwrap_or_default()
                .contains("1 pending approval")
        );

        let ask_view = engine.running[&scope].state.asks[0].clone();
        assert_eq!(
            ask_view.secret,
            Some(SecretPrompt {
                label: "Stripe test API key".into(),
                purpose: "Verify webhook signature check".into(),
                env_var: Some("STRIPE_API_KEY".into()),
                ttl_seconds: 300,
            })
        );
        let token = engine.running[&scope].tokens[&ask_view.id].clone();

        // Agent attempting `answer_ox_worker` against the secret request ID must fail!
        let self_answer = engine.parent_call(
            &caller,
            ParentCall::Answer {
                job_id: 1,
                request: ask_view.id.clone(),
                choice: Some(0),
                answers: Some(vec!["spoof".into()]),
            },
        );
        assert!(self_answer.is_err());

        // 3. Operator submits secret via `Client::SubmitSecret`.
        let raw_secret = "sk_test_NEVER_IN_CONTEXT_OR_LEDGER_778899";
        engine
            .submit_secret(
                7,
                "submit-1".into(),
                scope.clone(),
                ask_view.id.clone(),
                token,
                SecretString::new(raw_secret),
            )
            .unwrap();
        assert!(engine.running[&scope].state.asks.is_empty());
        assert!(
            !engine
                .work_blockers()
                .unwrap_or_default()
                .contains("pending approval")
        );

        let tool_reply = mcp_rx.recv().unwrap().unwrap();
        let reply_json = serde_json::to_string(&tool_reply).unwrap();
        assert!(
            !reply_json.contains(raw_secret),
            "MCP tool response must NEVER contain raw secret: {reply_json}"
        );
        assert_eq!(tool_reply["status"], "provided");
        assert_eq!(tool_reply["env_hint"], "STRIPE_API_KEY");
        let secret_path = PathBuf::from(tool_reply["path"].as_str().unwrap());
        assert_eq!(fs::read_to_string(&secret_path).unwrap(), raw_secret);

        // Verify no file in `root` outside `secrets-tmp` contains `raw_secret`.
        for entry in fs::read_dir(&root).unwrap().flatten() {
            let p = entry.path();
            if p.file_name().is_some_and(|n| n == VAULT_DIR_NAME) {
                continue;
            }
            if p.is_file() {
                let text = String::from_utf8_lossy(&fs::read(&p).unwrap()).into_owned();
                assert!(
                    !text.contains(raw_secret),
                    "durable file {} leaked secret!",
                    p.display()
                );
            }
        }

        // Ending/revoking the session immediately scrubs and unlinks the 0600 file!
        engine.revoke_session_secrets(&scope, "lead-1").unwrap();
        assert!(!secret_path.exists());

        // 4. Operator decline returns `{ "status": "declined" }` cleanly.
        let (dec_tx, dec_rx) = std::sync::mpsc::sync_channel(1);
        engine
            .request_secret(
                &caller,
                "Webhook secret".into(),
                "Optional replay test".into(),
                None,
                None,
                Replier::Channel(dec_tx),
            )
            .unwrap();
        let dec_ask = engine.running[&scope].state.asks[0].clone();
        let dec_tok = engine.running[&scope].tokens[&dec_ask.id].clone();
        engine
            .decline_secret(7, "decline-1".into(), scope.clone(), dec_ask.id, dec_tok)
            .unwrap();
        assert_eq!(
            dec_rx.recv().unwrap().unwrap(),
            json!({"status": "declined"})
        );

        // 5. Draining refuses new secret requests with `handover::REFUSAL`.
        engine.draining = Some(Instant::now() + Duration::from_secs(30));
        let (drain_tx, drain_rx) = std::sync::mpsc::sync_channel(1);
        engine
            .request_secret(
                &caller,
                "Draining key".into(),
                "Should refuse".into(),
                None,
                None,
                Replier::Channel(drain_tx),
            )
            .unwrap();
        assert_eq!(
            drain_rx.recv().unwrap().unwrap_err(),
            crate::handover::REFUSAL
        );
    }
}
