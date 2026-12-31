//! The stock OpenCode HTTP contract used by the OX host. Use on an I/O worker. An SSE
//! subscription is live only; a caller must reconcile history and approvals
//! after disconnect. The OX host owns the durable session registry.

mod api;
mod asks;
mod bootstrap;
mod events;
mod profile;
pub mod runtime;
#[path = "../../../src/sse.rs"]
mod sse;

use asks::NativeAsk;
pub use bootstrap::Hosted;
pub use events::{Event, Events};
use ox_desk_core::runtime::Access;
pub use profile::{Owner, Profile};

use reqwest::{
    Method, StatusCode, Url,
    blocking::{Client, RequestBuilder, Response},
    redirect::Policy,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fmt,
    io::{self, Read as _},
    net::{Ipv4Addr, SocketAddrV4},
    path::{Component, Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

pub(super) const MAX_WIRE_BYTES: usize = 8 * 1024 * 1024;
const MAX_PAGE: usize = 100;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
// Stock sends a heartbeat every ten seconds.
/// OpenCode names the tools of the OX MCP server `ox_workers_<tool>`.
const OX_TOOLS: &str = "ox_workers_*";
const EVENT_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug)]
pub enum Error {
    OwnerMismatch,
    InvalidInput(&'static str),
    InvalidResponse(&'static str),
    ResponseTooLarge,
    NativeStatus {
        operation: &'static str,
        status: StatusCode,
    },
    IncompatibleReply(&'static str),
    BlockedByCancellation,
    UnknownSession,
    TurnInProgress,
    ConflictingSend,
    AmbiguousSend,
    RegistryUnavailable,
    UnknownPermission,
    Transport(reqwest::Error),
    Io(io::Error),
    Json(serde_json::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OwnerMismatch => {
                out.write_str("OpenCode session belongs to another host, project, or billing route")
            }
            Self::InvalidInput(detail) | Self::InvalidResponse(detail) => out.write_str(detail),
            Self::ResponseTooLarge => {
                out.write_str("OpenCode JSON response exceeds the host transport limit")
            }
            Self::NativeStatus { operation, status } => {
                write!(out, "OpenCode could not {operation} (HTTP {status})")
            }
            Self::IncompatibleReply(operation) => {
                write!(
                    out,
                    "Installed OpenCode returned an incompatible response while attempting to {operation}"
                )
            }
            Self::BlockedByCancellation => {
                out.write_str("OpenCode cancellation is still being reconciled")
            }
            Self::UnknownSession => {
                out.write_str("OpenCode session is absent from this host route")
            }
            Self::TurnInProgress => out.write_str("An OpenCode turn is still in progress"),
            Self::ConflictingSend => {
                out.write_str("OpenCode send ID conflicts with the host receipt")
            }
            Self::AmbiguousSend => out.write_str(
                "OpenCode did not confirm the send; reconcile or stop the turn before trying again",
            ),
            Self::RegistryUnavailable => {
                out.write_str("OpenCode host registry must be reopened after a storage error")
            }
            Self::UnknownPermission => {
                out.write_str("OpenCode permission is no longer pending in this session")
            }
            Self::Transport(error) => error.fmt(out),
            Self::Io(error) => error.fmt(out),
            Self::Json(error) => error.fmt(out),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<reqwest::Error> for Error {
    fn from(error: reqwest::Error) -> Self {
        Self::Transport(error.without_url())
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

type Result<T> = std::result::Result<T, Error>;

/// Created or recovered by the owning adapter. A raw native identifier is
/// useful for persistence, but clients should never submit it as authority.
#[derive(Clone, Debug)]
pub struct Session {
    id: String,
    owner: Owner,
    profile_root: PathBuf,
}

impl Session {
    pub fn id(&self) -> &str {
        &self.id
    }

    #[cfg(test)]
    pub(super) fn test_stub(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            owner: Owner::new("test-host".into(), Path::new("/"), "test/model".into()).unwrap(),
            profile_root: PathBuf::from("/"),
        }
    }
}

#[derive(Debug, Deserialize)]
struct NativeSession {
    id: String,
    directory: PathBuf,
    #[serde(rename = "parentID")]
    parent_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct HistoryEntry {
    pub info: Value,
    pub parts: Vec<Value>,
}

#[derive(Debug)]
pub struct HistoryPage {
    pub entries: Vec<HistoryEntry>,
    pub before: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequest {
    pub id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub permission: String,
    pub patterns: Vec<String>,
    pub tool: Option<Value>,
    #[serde(default)]
    pub metadata: Value,
    #[serde(skip)]
    pub(super) reviewed_workdir: Option<PathBuf>,
}

fn shell_directory(input: &Value, default: Option<&Path>) -> Option<PathBuf> {
    let path = match input.get("workdir") {
        None => default?,
        Some(workdir) => Path::new(workdir.as_str()?),
    };
    (path.is_absolute() && !path.components().any(|part| part == Component::ParentDir))
        .then(|| path.to_owned())
}

fn v1_shell_directory(
    ask: &PermissionRequest,
    message: &str,
    call: &str,
    found: &HistoryEntry,
    project: &Path,
) -> Option<PathBuf> {
    if found.info["id"] != message || found.info["sessionID"] != ask.session_id {
        return None;
    }
    let mut parts = found
        .parts
        .iter()
        .filter(|part| part["type"] == "tool" && (part["callID"] == call || part["id"] == call));
    let part = parts.next()?;
    let input = &part["state"]["input"];
    let command = ask.metadata["command"].as_str()?;
    if parts.next().is_some()
        || part["tool"] != "bash"
        || part["sessionID"] != ask.session_id
        || part["messageID"] != message
        || input["command"] != command
    {
        return None;
    }
    shell_directory(input, Some(project))
}

#[derive(Clone, Copy, Debug)]
pub enum Decision {
    AllowOnce,
    AllowAlways,
    Reject,
}

/// Which session contract the installed server offers. The server's own
/// answers decide, never its version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Contract {
    /// `/session`, `/permission` and `/question` of OpenCode 1.
    Sessions,
    /// `/api` of OpenCode 2.
    Api,
}

pub struct Adapter {
    contract: Contract,
    client: Client,
    origin: Url,
    password: String,
    profile: Profile,
    /// Keep a fence after timeouts or ambiguous cancellation. A caller can
    /// continue reconciliation by calling cancel again from the same scope.
    fenced: HashSet<String>,
}

impl Adapter {
    /// The caller owns the child process and supplies the endpoint it observed
    /// at startup. Start it using all four XDG roots from this profile.
    pub fn connect(profile: Profile, address: SocketAddrV4, password: String) -> Result<Self> {
        if *address.ip() != Ipv4Addr::LOCALHOST || address.port() == 0 || password.is_empty() {
            return Err(Error::InvalidInput(
                "OpenCode requires an authenticated IPv4 loopback endpoint",
            ));
        }
        let origin = Url::parse(&format!("http://{address}/"))
            .map_err(|_| Error::InvalidInput("Invalid OpenCode endpoint"))?;
        let mut adapter = Self {
            contract: Contract::Sessions,
            client: Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .connect_timeout(IO_TIMEOUT)
                .timeout(EVENT_TIMEOUT)
                .build()?,
            origin,
            password,
            profile,
            fenced: HashSet::new(),
        };
        match adapter.json::<Health>(
            "check server health",
            Method::GET,
            &["global", "health"],
            &[],
            None,
        ) {
            Ok(health) if health.healthy => {}
            Ok(_) => return Err(Error::InvalidResponse("OpenCode server reported unhealthy")),
            // OpenCode 2 answers this path with its web page.
            Err(Error::IncompatibleReply(_)) if adapter.offers_api() => {
                adapter.contract = Contract::Api;
            }
            Err(error) => return Err(error),
        }
        if adapter.contract == Contract::Api {
            adapter.api_attest()?;
        } else {
            let paths: NativePaths = adapter.json(
                "attest the route's profile",
                Method::GET,
                &["path"],
                &[],
                None,
            )?;
            if paths.directory != adapter.profile.owner().project()
                || paths.state != adapter.profile.state_home().join("opencode")
                || paths.config != adapter.profile.config_home().join("opencode")
            {
                return Err(Error::OwnerMismatch);
            }
        }
        // These reads must work before a turn can be safely tracked or approved.
        // Session-specific operations verify their own replies when used.
        adapter.session_statuses()?;
        adapter.verify_authentication()?;
        adapter.permission_requests()?;
        Ok(adapter)
    }

    /// `access` adds the session rules of an OX preset. Without one the session
    /// follows the operator, project and agent rules alone.
    pub fn create(&self, owner: &Owner, title: &str, access: Option<Access>) -> Result<Session> {
        self.check_owner(owner)?;
        let rules = access
            .or(self.profile.ephemeral.then_some(Access::ReadOnly))
            .map(|access| self.rules(access))
            .transpose()?;
        if self.contract == Contract::Api {
            return self.session(self.api_create(title, rules)?);
        }
        let mut body = json!({ "title": title });
        if let Some(rules) = rules {
            body["permission"] = rules;
        }
        let native: NativeSession = self.json(
            "create a session",
            Method::POST,
            &["session"],
            &[],
            Some(body),
        )?;
        self.session(native)
    }

    /// Replace the session's own rules with those of an OX preset. They apply from
    /// the next tool call.
    pub fn set_access(&self, owner: &Owner, session: &Session, access: Access) -> Result<()> {
        self.check_owner(owner)?;
        let rules = self.rules(access)?;
        // OpenCode 2 answers the update with no content, OpenCode 1 with the session.
        let (path, body, status): (&[&str], _, _) = if self.contract == Contract::Api {
            (
                &["api", "session", session.id()],
                json!({ "permissions": rules }),
                StatusCode::NO_CONTENT,
            )
        } else {
            (
                &["session", session.id()],
                json!({ "permission": rules }),
                StatusCode::OK,
            )
        };
        self.request(
            "change the session's permissions",
            Method::PATCH,
            path,
            &[],
            Some(body),
            (status, Some(IO_TIMEOUT)),
        )?;
        Ok(())
    }

    /// The session rules of a preset, in the installed server's vocabulary. Stock
    /// reads them after the agent's and the project's, and the last match decides.
    /// The wildcard keeps a tool OX does not know from running unasked.
    fn rules(&self, access: Access) -> Result<Value> {
        let read = [
            ("*", "*", "ask"),
            // The OX tools hold the session to its own mode themselves.
            (OX_TOOLS, "*", "allow"),
            ("read", "*", "allow"),
            ("read", "*.env", "ask"),
            ("read", "*.env.*", "ask"),
            ("read", "*.env.example", "allow"),
            ("grep", "*", "allow"),
            ("glob", "*", "allow"),
            ("list", "*", "allow"),
            ("question", "*", "allow"),
        ];
        let rules: Vec<(&str, &str, &str)> = if self.profile.ephemeral {
            vec![("*", "*", "deny")]
        } else {
            match access {
                Access::Default => Vec::new(),
                Access::ReadOnly => read.into(),
                Access::Workspace => read.into_iter().chain([("edit", "*", "allow")]).collect(),
                Access::Yolo => vec![("*", "*", "allow")],
                _ => {
                    return Err(Error::InvalidInput(
                        "OpenCode has no such permission preset",
                    ));
                }
            }
        };
        let api = self.contract == Contract::Api;
        Ok(rules
            .into_iter()
            .map(|(action, resource, effect)| {
                if api {
                    json!({ "action": action, "resource": resource, "effect": effect })
                } else {
                    json!({ "permission": action, "pattern": resource, "action": effect })
                }
            })
            .collect())
    }

    /// Recover a session ID from the host's trusted durable registry.
    pub fn reopen_registered(&self, owner: &Owner, native_id: &str) -> Result<Session> {
        self.check_owner(owner)?;
        self.session(self.native_session(native_id)?)
    }

    fn native_session(&self, native_id: &str) -> Result<NativeSession> {
        check_id(native_id, "ses_")?;
        let native: NativeSession = if self.contract == Contract::Api {
            self.api_session(native_id)?
        } else {
            self.json(
                "reopen the session",
                Method::GET,
                &["session", native_id],
                &[],
                None,
            )?
        };
        if native.id != native_id {
            return Err(Error::InvalidResponse(
                "OpenCode returned a different session",
            ));
        }
        if native.directory != self.profile.owner().project() {
            return Err(Error::OwnerMismatch);
        }
        Ok(native)
    }

    /// Give the agent text it reads before the next prompt and the transcript
    /// does not show. OpenCode 2 holds a synthetic message until the session
    /// runs; OpenCode 1 carries it as a synthetic part of the prompt itself.
    pub fn push_context(&self, owner: &Owner, session: &Session, context: &str) -> Result<()> {
        let id = self.mutable_session(owner, session)?;
        if self.contract != Contract::Api {
            return Ok(());
        }
        self.api_synthetic(id, context)
    }

    pub fn push_text(
        &self,
        owner: &Owner,
        session: &Session,
        message_id: &str,
        text: &str,
        context: Option<&str>,
    ) -> Result<()> {
        self.push_message(owner, session, message_id, text, &[], context)
    }

    pub fn push_message(
        &self,
        owner: &Owner,
        session: &Session,
        message_id: &str,
        text: &str,
        images: &[ox_desk_core::mentions::ImageInput],
        context: Option<&str>,
    ) -> Result<()> {
        let id = self.mutable_session(owner, session)?;
        check_id(message_id, "msg_")?;
        if self.contract == Contract::Api {
            return self.api_prompt(id, message_id, text, images);
        }
        let mut parts = Vec::new();
        if let Some(context) = context {
            parts.push(json!({ "type": "text", "text": context, "synthetic": true }));
        }
        if !text.is_empty() || images.is_empty() {
            parts.push(json!({ "type": "text", "text": text }));
        }
        for image in images {
            let (mime, data) = image.read_base64()?;
            parts.push(json!({
                "type": "file",
                "mime": mime,
                "filename": image.label(),
                "url": format!("data:{mime};base64,{data}"),
            }));
        }
        self.request(
            "send a prompt",
            Method::POST,
            &["session", id, "prompt_async"],
            &[],
            Some(json!({
                "messageID": message_id,
                "model": { "providerID": "ox", "modelID": self.profile.owner().billing_alias() },
                "parts": parts
            })),
            (StatusCode::NO_CONTENT, Some(IO_TIMEOUT)),
        )?;
        Ok(())
    }

    pub fn history(
        &self,
        owner: &Owner,
        session: &Session,
        limit: usize,
        before: Option<&str>,
    ) -> Result<HistoryPage> {
        let id = self.check_session(owner, session)?;
        if !(1..=MAX_PAGE).contains(&limit) || before.is_some_and(|cursor| cursor.len() > 4096) {
            return Err(Error::InvalidInput(
                "OpenCode history requires a bounded page and valid cursor",
            ));
        }
        if self.contract == Contract::Api {
            return self.api_history(id, limit, before);
        }
        let count = limit.to_string();
        let mut query = vec![("limit", count.as_str())];
        if let Some(before) = before {
            query.push(("before", before));
        }
        let operation = "read session history";
        let response = self.request(
            operation,
            Method::GET,
            &["session", id, "message"],
            &query,
            None,
            (StatusCode::OK, Some(IO_TIMEOUT)),
        )?;
        let before = response
            .headers()
            .get("x-next-cursor")
            .map(|header| {
                header
                    .to_str()
                    .map(str::to_owned)
                    .map_err(|_| Error::InvalidResponse("Invalid OpenCode history cursor"))
            })
            .transpose()?;
        let entries: Vec<HistoryEntry> = read_json(response, operation)?;
        if entries.len() > limit
            || entries.iter().any(|entry| {
                !entry.info["id"]
                    .as_str()
                    .is_some_and(|message| check_id(message, "msg_").is_ok())
                    || entry.info["sessionID"] != id
                    || entry.parts.iter().any(|part| {
                        part["sessionID"] != id || part["messageID"] != entry.info["id"]
                    })
            })
        {
            return Err(Error::InvalidResponse(
                "OpenCode history contained records outside the requested page or session",
            ));
        }
        Ok(HistoryPage { entries, before })
    }

    pub fn events(&self, owner: &Owner, session: &Session) -> Result<Events> {
        let id = self.check_session(owner, session)?;
        self.open_events(Some(id.to_owned()))
    }

    pub fn route_events(&self, owner: &Owner) -> Result<Events> {
        self.check_owner(owner)?;
        self.open_events(None)
    }

    fn open_events(&self, session: Option<String>) -> Result<Events> {
        let response = self.request(
            "open the native event stream",
            Method::GET,
            if self.contract == Contract::Api {
                &["api", "event"]
            } else {
                &["event"]
            },
            &[],
            None,
            // The blocking client default applies to each read. An override on
            // the request would also expire the entire live response body.
            (StatusCode::OK, None),
        )?;
        Events::new(response, session, self.contract == Contract::Api)
    }

    pub fn pending(&self, owner: &Owner, session: &Session) -> Result<Vec<PermissionRequest>> {
        let id = self.mutable_session(owner, session)?;
        self.pending_in(id)
    }

    pub fn is_idle(&self, owner: &Owner, session: &Session) -> Result<bool> {
        let id = self.check_session(owner, session)?;
        if self.contract == Contract::Api {
            return self.api_is_idle(id);
        }
        Ok(self
            .session_statuses()?
            .get(id)
            .is_none_or(|status| status.kind == "idle"))
    }

    fn session_statuses(&self) -> Result<HashMap<String, NativeStatus>> {
        if self.contract == Contract::Api {
            return self.api_statuses().map(|()| HashMap::new());
        }
        self.json(
            "read session status",
            Method::GET,
            &["session", "status"],
            &[],
            None,
        )
    }

    pub fn answer(
        &self,
        owner: &Owner,
        session: &Session,
        request_id: &str,
        decision: Decision,
    ) -> Result<()> {
        let id = self.mutable_session(owner, session)?;
        check_id(request_id, "per_")?;
        if !self.pending_in(id)?.iter().any(|ask| ask.id == request_id) {
            return Err(Error::UnknownPermission);
        }
        match self.reply(id, request_id, decision) {
            Err(Error::NativeStatus {
                status: StatusCode::NOT_FOUND,
                ..
            }) => Err(Error::UnknownPermission),
            result => result,
        }
    }

    /// Stop the turn and resolve any native asks left behind by stock abort.
    /// The host must also fence its own receipts before calling this method.
    pub fn cancel(&mut self, owner: &Owner, session: &Session) -> Result<()> {
        self.cancel_scoped(owner, session, None)
    }

    fn cancel_turn(
        &mut self,
        owner: &Owner,
        session: &Session,
        tasks: &HashSet<String>,
    ) -> Result<()> {
        self.cancel_scoped(owner, session, Some(tasks))
    }

    fn cancel_scoped(
        &mut self,
        owner: &Owner,
        session: &Session,
        tasks: Option<&HashSet<String>>,
    ) -> Result<()> {
        let id = self.check_session(owner, session)?.to_owned();
        self.fenced.insert(id.clone());
        if self.contract == Contract::Api {
            self.api_interrupt(&id)?;
        } else {
            let aborted: bool = self.json(
                "abort the turn",
                Method::POST,
                &["session", &id, "abort"],
                &[],
                Some(json!({})),
            )?;
            if !aborted {
                return Err(Error::InvalidResponse(
                    "OpenCode did not acknowledge cancellation",
                ));
            }
        }
        let deadline = Instant::now() + IO_TIMEOUT;
        while !self.is_idle(owner, session)? {
            if Instant::now() >= deadline {
                return Err(Error::BlockedByCancellation);
            }
            thread::sleep(Duration::from_millis(25));
        }
        let pending = |adapter: &Self| match tasks {
            Some(tasks) => adapter.pending_turn_in(&id, tasks),
            None => Ok(adapter
                .pending_in(&id)?
                .into_iter()
                .map(NativeAsk::Permission)
                .collect()),
        };
        for ask in pending(self)? {
            if Instant::now() >= deadline {
                return Err(Error::BlockedByCancellation);
            }
            if let Err(error) = self.reject_native(&ask)
                && !matches!(
                    error,
                    Error::NativeStatus {
                        status: StatusCode::NOT_FOUND,
                        ..
                    }
                )
            {
                return Err(error);
            }
        }
        if !pending(self)?.is_empty() {
            return Err(Error::BlockedByCancellation);
        }
        self.fenced.remove(&id);
        Ok(())
    }

    fn check_owner(&self, owner: &Owner) -> Result<()> {
        if owner != self.profile.owner() {
            return Err(Error::OwnerMismatch);
        }
        Ok(())
    }

    fn session(&self, native: NativeSession) -> Result<Session> {
        check_id(&native.id, "ses_")?;
        if native.directory != self.profile.owner().project() {
            return Err(Error::OwnerMismatch);
        }
        Ok(Session {
            id: native.id,
            owner: self.profile.owner().clone(),
            profile_root: self.profile.root().to_owned(),
        })
    }

    fn check_session<'a>(&self, owner: &Owner, session: &'a Session) -> Result<&'a str> {
        self.check_owner(owner)?;
        if &session.owner != owner || session.profile_root != self.profile.root() {
            return Err(Error::OwnerMismatch);
        }
        Ok(&session.id)
    }

    fn mutable_session<'a>(&self, owner: &Owner, session: &'a Session) -> Result<&'a str> {
        let id = self.check_session(owner, session)?;
        if self.fenced.contains(id) {
            return Err(Error::BlockedByCancellation);
        }
        Ok(id)
    }

    fn pending_in(&self, session_id: &str) -> Result<Vec<PermissionRequest>> {
        let scoped: Vec<_> = self
            .permission_requests()?
            .into_iter()
            .filter(|ask| ask.session_id == session_id)
            .collect();
        for ask in &scoped {
            check_id(&ask.id, "per_")?;
        }
        Ok(scoped)
    }

    fn permission_requests(&self) -> Result<Vec<PermissionRequest>> {
        if self.contract == Contract::Api {
            return self.api_permissions();
        }
        self.json(
            "list pending permissions",
            Method::GET,
            &["permission"],
            &[],
            None,
        )
    }

    fn verify_v1_shell_directory(&self, ask: &mut PermissionRequest) {
        let Some((message, call)) = ask
            .tool
            .as_ref()
            .and_then(|tool| Some((tool["messageID"].as_str()?, tool["callID"].as_str()?)))
        else {
            return;
        };
        if ask.permission != "bash"
            || check_id(&ask.session_id, "ses_").is_err()
            || check_id(message, "msg_").is_err()
        {
            return;
        }
        if let Ok(found) = self.json::<HistoryEntry>(
            "read the tool call of a permission",
            Method::GET,
            &["session", &ask.session_id, "message", message],
            &[],
            None,
        ) {
            ask.reviewed_workdir =
                v1_shell_directory(ask, message, call, &found, self.profile.owner().project());
        }
    }

    fn reply(&self, session: &str, request: &str, decision: Decision) -> Result<()> {
        if self.contract == Contract::Api {
            return self.api_reply(session, request, decision);
        }
        let reply = match decision {
            Decision::AllowOnce => "once",
            Decision::AllowAlways => "always",
            Decision::Reject => "reject",
        };
        let ok: bool = self.json(
            "resolve a permission",
            Method::POST,
            &["permission", request, "reply"],
            &[],
            Some(json!({ "reply": reply })),
        )?;
        if ok {
            Ok(())
        } else {
            Err(Error::InvalidResponse(
                "OpenCode did not acknowledge the permission reply",
            ))
        }
    }

    fn json<T: DeserializeOwned>(
        &self,
        operation: &'static str,
        method: Method,
        path: &[&str],
        query: &[(&str, &str)],
        body: Option<Value>,
    ) -> Result<T> {
        let response = self.request(
            operation,
            method,
            path,
            query,
            body,
            (StatusCode::OK, Some(IO_TIMEOUT)),
        )?;
        read_json(response, operation)
    }

    fn verify_authentication(&self) -> Result<()> {
        let response = self
            .request_builder(
                Method::GET,
                if self.contract == Contract::Api {
                    &["api", "session", "active"]
                } else {
                    &["session", "status"]
                },
                &[],
            )?
            .timeout(IO_TIMEOUT)
            .send()?;
        if !matches!(
            response.status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ) {
            return Err(Error::InvalidResponse(
                "Installed OpenCode did not require authentication for session status",
            ));
        }
        Ok(())
    }

    fn request_builder(
        &self,
        method: Method,
        path: &[&str],
        query: &[(&str, &str)],
    ) -> Result<RequestBuilder> {
        let mut url = self.origin.clone();
        url.path_segments_mut()
            .map_err(|_| Error::InvalidInput("Invalid OpenCode endpoint"))?
            .pop_if_empty()
            .extend(path);
        url.query_pairs_mut()
            .append_pair("directory", self.profile.owner().directory())
            .extend_pairs(query.iter().copied());
        Ok(self.client.request(method, url))
    }

    fn request(
        &self,
        operation: &'static str,
        method: Method,
        path: &[&str],
        query: &[(&str, &str)],
        body: Option<Value>,
        (status, timeout): (StatusCode, Option<Duration>),
    ) -> Result<Response> {
        let mut request = self
            .request_builder(method, path, query)?
            .basic_auth("opencode", Some(&self.password));
        if let Some(timeout) = timeout {
            request = request.timeout(timeout);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send()?;
        if response.status() != status {
            return Err(Error::NativeStatus {
                operation,
                status: response.status(),
            });
        }
        Ok(response)
    }
}

#[derive(Deserialize)]
struct Health {
    healthy: bool,
}

#[derive(Deserialize)]
struct NativeStatus {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct NativePaths {
    directory: PathBuf,
    state: PathBuf,
    config: PathBuf,
}

fn read_json<T: DeserializeOwned>(response: Response, operation: &'static str) -> Result<T> {
    let mut body = Vec::new();
    response
        .take((MAX_WIRE_BYTES + 1) as u64)
        .read_to_end(&mut body)?;
    if body.len() > MAX_WIRE_BYTES {
        return Err(Error::ResponseTooLarge);
    }
    serde_json::from_slice(&body).map_err(|_| Error::IncompatibleReply(operation))
}

fn check_id(id: &str, prefix: &str) -> Result<()> {
    if id.len() > 256
        || !id.strip_prefix(prefix).is_some_and(|tail| {
            !tail.is_empty()
                && tail
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
    {
        return Err(Error::InvalidInput("Invalid OpenCode identifier"));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
