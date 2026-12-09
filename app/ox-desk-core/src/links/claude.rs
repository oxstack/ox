//! One stock Claude Code process per session. OX selects the native account or relay.
use crate::claude::{Account, ControlReply, Decoder, Event as Frame};
pub use crate::runtime::Billing;
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    io,
    path::PathBuf,
    process::Command,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
};

pub mod context;
mod process;
pub(crate) use process::ReapStatus;
pub const INIT_ID: &str = "ox-init";

pub struct Launch {
    pub ox: PathBuf,
    pub path: OsString,
    pub project: PathBuf,
    pub billing: Billing,
    pub session: Session,
    /// `None` passes no `--permission-mode`: Claude Code's configured default.
    pub permission_mode: Option<String>,
    /// A worker launch carries the shared worker contract (tools, sandbox
    /// settings); an ordinary session passes `None`.
    pub contract: Option<crate::claude_worker_contract::Contract>,
    /// The selected subscription model or exact worker pin, passed as `--model` so the
    /// first inference already uses it. Ignored on an API route, whose alias is the model.
    pub model: Option<String>,
    /// Optional initial reasoning effort level, passed as `--effort`.
    pub effort: Option<String>,
    /// The operator's stock-client options file (`stock_options::file`) that an
    /// ordinary session applies. `None` applies none.
    pub stock_clients: Option<PathBuf>,
}
#[derive(Clone, Debug)]
pub enum Session {
    New(String),
    Resume(String),
    Fork { source: String, id: String },
}
impl Session {
    pub fn id(&self) -> &str {
        match self {
            Self::New(id) | Self::Resume(id) | Self::Fork { id, .. } => id,
        }
    }
}

#[derive(Debug)]
pub enum Event {
    Frame(Frame),
    SignInRequired,
    Closed { reason: String },
}

impl Launch {
    fn command(&self) -> io::Result<Command> {
        let mut cmd = Command::new(&self.ox);
        cmd.current_dir(&self.project)
            .env("PATH", &self.path)
            .arg("claude");
        if std::env::var_os("OX_HOST_LIFETIME_SOCKET").is_some() {
            let tag = match self.billing {
                Billing::Api(_) => "api",
                Billing::Subscription => "subscription",
            };
            let route = crate::runtime::Route {
                runtime: crate::runtime::Runtime::Claude,
                billing: self.billing.clone(),
            };
            cmd.env(
                "OX_HOST_WORKER_ROUTE",
                serde_json::to_string(&route).expect("serializable billing route"),
            )
            .env(
                "OX_MEMORY_MAX_SENSITIVITY",
                crate::memory::route_sensitivity_ceiling(&route).as_str(),
            )
            .env(
                "OX_HOST_WORKER_PARENT",
                format!("claude:{tag}:{}", self.session.id()),
            );
        }
        match &self.billing {
            Billing::Subscription => {
                cmd.arg("--subscription");
                if let Some(model) = self
                    .model
                    .as_deref()
                    .filter(|m| crate::claude_models::valid_model(m))
                {
                    cmd.args(["--model", model]);
                }
            }
            Billing::Api(alias) => {
                let model = self
                    .model
                    .as_deref()
                    .filter(|m| crate::runtime::same_api_provider(alias, m))
                    .unwrap_or(alias);
                cmd.args(["--model", model]);
            }
        }
        if self.contract.is_none() {
            let options =
                crate::stock_options::Options::load(self.stock_clients.as_deref(), "claude")?;
            options.forward_environment(&mut cmd)?;
            cmd.args(options.args);
        } else {
            cmd.env_remove("OX_HOST_STOCK_ENV");
        }
        cmd.args([
            "-p",
            "--verbose",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--include-partial-messages",
            "--replay-user-messages",
            "--permission-prompt-tool",
            "stdio",
        ]);
        if let Some(mode) = &self.permission_mode {
            cmd.args(["--permission-mode", mode]);
        }
        if let Some(effort) = self
            .effort
            .as_deref()
            .filter(|e| !e.trim().is_empty() && !e.starts_with('-'))
        {
            cmd.args(["--effort", effort]);
        }
        cmd.arg(
            if self.permission_mode.as_deref() == Some("bypassPermissions") {
                "--dangerously-skip-permissions"
            } else {
                "--allow-dangerously-skip-permissions"
            },
        );
        if let Some(contract) = &self.contract {
            cmd.args(contract.args());
        }
        match &self.session {
            Session::New(id) => {
                cmd.args(["--session-id", id]);
            }
            Session::Resume(id) => {
                cmd.args(["--resume", id]);
            }
            Session::Fork { source, id } => {
                cmd.args(["--resume", source, "--fork-session", "--session-id", id]);
            }
        }
        Ok(cmd)
    }
}

pub struct Link {
    _credential: Option<crate::helper_identity::Credential>,
    process: process::Process,
    ready: Arc<AtomicBool>,
    session_id: String,
    billing: Billing,
    seq: AtomicU64,
    /// Accepted submits awaiting their `UserPromptSubmit` callback, in stdin order.
    ledger: Arc<Mutex<context::Ledger>>,
}

impl Link {
    pub fn spawn(
        launch: Launch,
        receive: impl Fn(Event) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let ready = Arc::new(AtomicBool::new(false));
        let initialized = ready.clone();
        let billing = launch.billing.clone();
        let session_id = launch.session.id().to_owned();
        let project = launch.project.canonicalize()?;
        let receive = Arc::new(receive);
        let output = receive.clone();
        let mut decoder = Decoder::default();
        let mut approvals = BashApprovalDirectories::default();
        let mut project_checked = false;
        let ledger = Arc::new(Mutex::new(context::Ledger::default()));
        let answers = ledger.clone();
        let writer = Arc::new(OnceLock::<mpsc::Sender<Value>>::new());
        let hook_writer = writer.clone();
        let mut command = launch.command()?;
        let credential = crate::helper_identity::Credential::issue(&mut command)?;
        let process = process::Process::spawn(
            command,
            move |line| {
                let row: Value = serde_json::from_slice(line).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "Invalid Claude stream JSON")
                })?;
                if let Some((id, prompt)) = context_request(&row) {
                    // Answer on receipt: stock Claude drops the prompt if this times out.
                    let answer = answers
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .answer(prompt);
                    let sent = hook_writer.get().is_some_and(|w| {
                        w.send(
                            json!({"type":"control_response","response":{"subtype":"success",
                            "request_id":id,"response":context::reply(&answer)}}),
                        )
                        .is_ok()
                    });
                    return if sent {
                        Ok(())
                    } else {
                        Err(io::Error::other("Claude Code writer closed"))
                    };
                }
                if let Some(id) = bash_approval_callback(&row) {
                    let directory = approvals.observe(&row["request"], &session_id);
                    // Record the directory without deciding the tool request.
                    let sent = hook_writer.get().is_some_and(|w| {
                        w.send(
                            json!({"type":"control_response","response":{"subtype":"success",
                            "request_id":id,"response":{}}}),
                        )
                        .is_ok()
                    });
                    return if sent {
                        if let Some(directory) = directory {
                            output(Event::Frame(directory));
                        }
                        Ok(())
                    } else {
                        Err(io::Error::other("Claude Code writer closed"))
                    };
                }
                for mut frame in decoder.decode_value(row)? {
                    if let Frame::ControlReply(reply) = &frame
                        && reply.request_id == INIT_ID
                    {
                        verify_initialization(reply, &billing)?;
                        initialized.store(true, Ordering::Release);
                    }
                    if !initialized.load(Ordering::Acquire) {
                        continue;
                    }
                    if let Frame::Init(init) = &frame {
                        // Claude Code repeats init on every turn and reports the Bash
                        // tool's current directory, which follows `cd`. Only the
                        // first init must match the project; later ones only the session.
                        let first = !project_checked;
                        project_checked = true;
                        if init.session_id != session_id
                            || first && std::path::Path::new(&init.cwd).canonicalize()? != project
                        {
                            return Err(io::Error::other(
                                "Claude Code opened a different project or session",
                            ));
                        }
                    }
                    match &mut frame {
                        Frame::Ask(ask) => approvals.bind(ask),
                        Frame::CancelAsk(request) => approvals.cancel(request),
                        Frame::Result(_) => approvals = BashApprovalDirectories::default(),
                        _ => {}
                    }
                    output(Event::Frame(frame));
                }
                Ok(())
            },
            ready.clone(),
            move |reason, needs_login| {
                if needs_login {
                    receive(Event::SignInRequired);
                }
                receive(Event::Closed { reason });
            },
        )?;
        let _ = writer.set(process.writer());
        let mut request = json!({"subtype":"initialize","forwardSubagentText":true});
        let fields = context::initialize_fields(&launch.billing, launch.contract.is_some());
        request
            .as_object_mut()
            .expect("initialize object")
            .extend(fields.as_object().expect("context fields").clone());
        process.send(json!({"type":"control_request","request_id":INIT_ID,"request":request}))?;
        Ok(Self {
            _credential: credential,
            process,
            ready,
            session_id: launch.session.id().to_owned(),
            billing: launch.billing,
            seq: AtomicU64::new(1),
            ledger,
        })
    }
    pub fn session_id(&self) -> &str {
        &self.session_id
    }
    pub(crate) fn reap_status(&self) -> ReapStatus {
        self.process.reap_status()
    }
    pub(crate) fn process_group(&self) -> u32 {
        self.process.group
    }
    /// Sends a user message without a known submitting interface; the model is
    /// told the interface is unknown.
    pub fn send_user(&self, uuid: &str, content: Vec<Value>) -> io::Result<()> {
        self.submit(uuid, content, None)
    }
    /// Sends a user message and delivers `context` (for example which OX
    /// interface sent it) to the model alongside that message only. The user's
    /// content is sent unchanged; the context never enters it or its replay.
    pub fn send_user_with_context(
        &self,
        uuid: &str,
        content: Vec<Value>,
        context: &str,
    ) -> io::Result<()> {
        self.submit(uuid, content, Some(context))
    }
    fn submit(&self, uuid: &str, content: Vec<Value>, context: Option<&str>) -> io::Result<()> {
        // Record and write under one lock so the ledger order is the stdin order.
        let mut ledger = self.ledger.lock().unwrap_or_else(|e| e.into_inner());
        let seq = ledger.submit(&content, context);
        let sent = self.send(
            json!({"type":"user","uuid":uuid,"session_id":self.session_id,
            "parent_tool_use_id":Value::Null,"message":{"role":"user","content":content}}),
        );
        if sent.is_err() {
            ledger.withdraw(seq);
        }
        sent
    }
    pub fn interrupt(&self) -> io::Result<String> {
        self.control(json!({"subtype":"interrupt"}))
    }
    pub fn set_mode(&self, mode: &str) -> io::Result<String> {
        self.control(json!({"subtype":"set_permission_mode","mode":mode}))
    }
    pub fn set_model(&self, model: &str) -> io::Result<String> {
        if let Billing::Api(alias) = &self.billing
            && !crate::runtime::same_api_provider(alias, model)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Open the selected OX API route to change its billing alias",
            ));
        }
        self.control(json!({"subtype":"set_model","model":model}))
    }
    pub fn set_effort(&self, effort: &str) -> io::Result<String> {
        self.control(json!({
            "subtype": "apply_flag_settings",
            "settings": { "effortLevel": effort }
        }))
    }
    fn control(&self, request: Value) -> io::Result<String> {
        let id = format!("ox-{}", self.seq.fetch_add(1, Ordering::Relaxed));
        self.send(json!({"type":"control_request","request_id":id,"request":request}))?;
        Ok(id)
    }
    pub fn respond(&self, id: &str, payload: Value) -> io::Result<()> {
        self.send(json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":payload}}))
    }
    pub fn reject_request(&self, id: &str, message: &str) -> io::Result<()> {
        self.send(json!({"type":"control_response","response":{"subtype":"error","request_id":id,"error":message}}))
    }
    fn send(&self, value: Value) -> io::Result<()> {
        if !self.ready.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Claude Code is connecting",
            ));
        }
        self.process.send(value)
    }
}

/// The request ID and prompt of an OX context callback.
fn context_request(row: &Value) -> Option<(&str, &str)> {
    let request = &row["request"];
    if row["type"] != "control_request"
        || request["subtype"] != "hook_callback"
        || request["callback_id"] != context::CALLBACK_ID
        || request["input"]["hook_event_name"] != "UserPromptSubmit"
    {
        return None;
    }
    Some((
        row["request_id"].as_str()?,
        request["input"]["prompt"].as_str().unwrap_or(""),
    ))
}

fn bash_approval_callback(row: &Value) -> Option<&str> {
    let request = &row["request"];
    if row["type"] != "control_request"
        || request["subtype"] != "hook_callback"
        || request["callback_id"] != context::BASH_APPROVAL_CALLBACK_ID
    {
        return None;
    }
    row["request_id"].as_str()
}

struct BashApprovalDirectory {
    command: String,
    cwd: std::path::PathBuf,
}

struct WaitingBashApproval {
    command: String,
    request_id: Option<String>,
}

/// Claude may send either the permission hook or the approval first. Correlate
/// the native cwd using the exact session, tool call, and command in both orders.
#[derive(Default)]
struct BashApprovalDirectories {
    observed: std::collections::HashMap<String, BashApprovalDirectory>,
    waiting: std::collections::HashMap<String, WaitingBashApproval>,
}

impl BashApprovalDirectories {
    fn observe(&mut self, request: &Value, session: &str) -> Option<Frame> {
        let input = &request["input"];
        if input["hook_event_name"] != "PermissionRequest"
            || input["tool_name"] != "Bash"
            || input["session_id"] != session
            || input["agent_id"].is_string()
        {
            return None;
        }
        let id = request["tool_use_id"]
            .as_str()
            .filter(|id| !id.is_empty())?;
        let command = input["tool_input"]["command"].as_str()?;
        let cwd = input["cwd"]
            .as_str()
            .map(std::path::PathBuf::from)
            .filter(|cwd| cwd.is_absolute())?;

        if let Some(ask) = self.waiting.remove(id) {
            if ask.command != command {
                return None;
            }
            return Some(Frame::BashApprovalDirectory {
                request_id: ask.request_id?,
                tool_use_id: id.to_owned(),
                command: command.to_owned(),
                cwd,
            });
        }
        if self.observed.len() >= 64 {
            self.observed.clear();
        }
        self.observed.insert(
            id.to_owned(),
            BashApprovalDirectory {
                command: command.to_owned(),
                cwd,
            },
        );
        None
    }

    fn bind(&mut self, ask: &mut crate::claude::Permission) {
        let observed = self.observed.remove(&ask.tool_use_id);
        if ask.tool != "Bash" || ask.agent_id.is_some() || ask.parent_tool_use_id.is_some() {
            return;
        }
        let Some(command) = ask.input["command"].as_str() else {
            return;
        };
        if let Some(observed) = observed.filter(|record| record.command == command) {
            ask.cwd = Some(observed.cwd);
            return;
        }
        if self.waiting.len() >= 64 {
            self.waiting.clear();
        }
        self.waiting.insert(
            ask.tool_use_id.clone(),
            WaitingBashApproval {
                command: command.to_owned(),
                request_id: Some(ask.request_id.clone()),
            },
        );
    }

    fn cancel(&mut self, request: &str) {
        for ask in self.waiting.values_mut() {
            if ask.request_id.as_deref() == Some(request) {
                ask.request_id = None;
            }
        }
    }
}

pub fn minimum() -> &'static str {
    include_str!("../../../gate.toml")
        .split_once("[claude]")
        .expect("Claude gate section")
        .1
        .lines()
        .map(str::trim)
        .find_map(|s| {
            s.strip_prefix("minimum_version = ")?
                .strip_prefix('"')?
                .strip_suffix('"')
        })
        .expect("Claude version floor")
}
fn version(s: &str) -> Option<([u32; 3], bool)> {
    let s = s.split('+').next()?;
    let (numbers, pre) = s.split_once('-').map_or((s, false), |(n, _)| (n, true));
    let mut p = numbers.split('.');
    let n = [
        p.next()?.parse().ok()?,
        p.next()?.parse().ok()?,
        p.next()?.parse().ok()?,
    ];
    p.next().is_none().then_some((n, pre))
}

fn verify_initialization(reply: &ControlReply, billing: &Billing) -> io::Result<()> {
    let required = version(minimum()).expect("valid Claude version floor").0;
    let caps = reply
        .capabilities()
        .ok_or_else(|| io::Error::other("Claude Code did not initialize the stream controls"))?;
    let actual = caps.claude_code_version.as_deref().and_then(version);
    if !actual.is_some_and(|(n, pre)| n > required || n == required && !pre) {
        eprintln!(
            "ox: Claude Code {} is outside the tested version range ({} and later).",
            caps.claude_code_version
                .as_deref()
                .unwrap_or("(unknown version)"),
            minimum()
        );
    }
    if !matches_account(billing, &caps.account) {
        let key = caps
            .account
            .api_key_source
            .as_deref()
            .filter(|s| *s != "none")
            .or_else(|| {
                caps.account
                    .token_source
                    .as_deref()
                    .filter(|s| *s != "none")
                    .filter(|_| *billing == Billing::Subscription)
            });
        // A key in the environment is not fixed by signing in, so it is not a sign-in error.
        if let (Some(source), Billing::Subscription) = (key, billing) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "Claude Code is using {source} from your environment instead of your Claude subscription. Unset it, or choose an API model route, then press Reconnect."
                ),
            ));
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            match billing {
                Billing::Subscription => {
                    "Claude Code could not verify the subscription for this session. Open the project terminal and run ox claude --subscription to check for startup prompts."
                }
                Billing::Api(_) => {
                    "Claude Code is not using the saved OX API key for this model route. Press Reconnect, or choose another model route."
                }
            },
        ));
    }
    Ok(())
}
fn matches_account(billing: &Billing, account: &Account) -> bool {
    if account.api_provider.as_deref() != Some("firstParty")
        || account
            .api_key_source
            .as_deref()
            .is_some_and(|s| s != "none")
    {
        return false;
    }
    let source = account.token_source.as_deref();
    match billing {
        Billing::Subscription => {
            matches!(source, None | Some("none"))
                && account
                    .subscription_type
                    .as_deref()
                    .is_some_and(|s| !s.is_empty())
        }
        Billing::Api(_) => source == Some("ANTHROPIC_AUTH_TOKEN"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude_worker_contract::Contract;

    fn native_bash_callback() -> Value {
        json!({
            "type": "control_request",
            "request_id": "hook-1",
            "request": {
                "subtype": "hook_callback",
                "callback_id": context::BASH_APPROVAL_CALLBACK_ID,
                "tool_use_id": "toolu_1",
                "input": {
                    "session_id": "session-1",
                    "cwd": "/project/subdir",
                    "hook_event_name": "PermissionRequest",
                    "tool_name": "Bash",
                    "tool_input": {"command": "sudo apt update"}
                }
            }
        })
    }

    fn native_bash_ask() -> crate::claude::Permission {
        let frames = Decoder::default()
            .decode_value(json!({
                "type": "control_request",
                "request_id": "permission-1",
                "request": {
                    "subtype": "can_use_tool",
                    "tool_use_id": "toolu_1",
                    "tool_name": "Bash",
                    "input": {"command": "sudo apt update", "cwd": "/unverified"}
                }
            }))
            .unwrap();
        let Frame::Ask(ask) = frames.into_iter().next().unwrap() else {
            panic!("expected a native Bash approval");
        };
        ask
    }

    #[test]
    fn bash_approval_uses_native_hook_directory_once() {
        let config = context::initialize_fields(&Billing::Subscription, false);
        let hook = &config["hooks"]["PermissionRequest"][0];
        assert_eq!(hook["matcher"], "Bash");
        assert_eq!(
            hook["hookCallbackIds"][0],
            context::BASH_APPROVAL_CALLBACK_ID
        );

        let mut approvals = BashApprovalDirectories::default();
        let callback = native_bash_callback();
        assert_eq!(bash_approval_callback(&callback), Some("hook-1"));
        let mut ask = native_bash_ask();
        assert_eq!(ask.cwd, None);
        assert!(
            approvals
                .observe(&callback["request"], "session-1")
                .is_none()
        );
        approvals.bind(&mut ask);
        assert_eq!(ask.cwd, Some("/project/subdir".into()));
        let mut repeated = native_bash_ask();
        approvals.bind(&mut repeated);
        assert_eq!(repeated.cwd, None);
        assert_eq!(
            ask.deny("Denied by user"),
            json!({"behavior":"deny","message":"Denied by user"})
        );
    }

    #[test]
    fn bash_approval_enriches_an_ask_that_arrives_before_the_callback() {
        let callback = native_bash_callback();
        let request = &callback["request"];
        let mut approvals = BashApprovalDirectories::default();
        let mut ask = native_bash_ask();

        approvals.bind(&mut ask);
        assert_eq!(ask.cwd, None);
        let update = approvals.observe(request, "session-1").unwrap();
        let Frame::BashApprovalDirectory {
            request_id,
            tool_use_id,
            command,
            cwd,
        } = update
        else {
            panic!("expected a directory update for the outstanding request");
        };
        assert_eq!(request_id, ask.request_id);
        assert_eq!(tool_use_id, ask.tool_use_id);
        assert_eq!(ask.input["command"], command);
        assert_eq!(cwd, std::path::Path::new("/project/subdir"));
    }

    #[test]
    fn bash_approval_requires_exact_top_level_tool_and_native_session() {
        let callback = native_bash_callback();
        let request = &callback["request"];
        let mut approvals = BashApprovalDirectories::default();
        let mut ask = native_bash_ask();

        assert!(approvals.observe(request, "other-session").is_none());
        let mut untrusted = request.clone();
        untrusted["input"]["agent_id"] = json!("child-agent");
        assert!(approvals.observe(&untrusted, "session-1").is_none());
        let mut relative = request.clone();
        relative["input"]["cwd"] = json!("relative-dir");
        assert!(approvals.observe(&relative, "session-1").is_none());
        approvals.bind(&mut ask);
        assert_eq!(ask.cwd, None);

        let mut wrong_id = request.clone();
        wrong_id["tool_use_id"] = json!("other-tool");
        assert!(approvals.observe(&wrong_id, "session-1").is_none());
        let mut wrong_command = request.clone();
        wrong_command["input"]["tool_input"]["command"] = json!("sudo apt upgrade");
        assert!(approvals.observe(&wrong_command, "session-1").is_none());

        approvals.bind(&mut ask);
        approvals.cancel(&ask.request_id);
        assert!(approvals.observe(request, "session-1").is_none());
        assert!(!approvals.observed.contains_key(&ask.tool_use_id));

        let mut child = native_bash_ask();
        child.parent_tool_use_id = Some("parent-tool".into());
        assert!(approvals.observe(request, "session-1").is_none());
        approvals.bind(&mut child);
        assert_eq!(child.cwd, None);
    }

    fn args(billing: Billing, contract: Option<Contract>) -> Vec<String> {
        let launch = Launch {
            ox: "ox".into(),
            path: "/usr/bin".into(),
            project: "/".into(),
            billing,
            session: Session::New("id".into()),
            permission_mode: Some("acceptEdits".into()),
            contract,
            model: None,
            effort: None,
            stock_clients: None,
        };
        launch
            .command()
            .unwrap()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    /// The hosted launch carries exactly the policy arguments the standalone
    /// builder passes, for both billing routes; an ordinary session carries none.
    #[test]
    fn hosted_write_launch_matches_the_shared_contract() {
        for sandboxed in [true, false] {
            let contract = Contract::with_support(true, false, sandboxed);
            for billing in [Billing::Subscription, Billing::Api("alias".into())] {
                let hosted = args(billing.clone(), Some(contract));
                let policy = contract.args();
                assert!(
                    hosted.windows(policy.len()).any(|w| w == policy.as_slice()),
                    "{hosted:?}"
                );
                // A write worker has its shell and the sandbox settings either way;
                // Claude Code decides whether the sandbox runs.
                assert!(hosted.iter().any(|a| a == "--settings"));
                let tools = hosted.iter().position(|a| a == "--tools").unwrap();
                assert_eq!(hosted[tools + 1], "default");
                let plain = args(billing, None);
                assert!(!plain.iter().any(|a| a == "--tools" || a == "--settings"));
            }
        }
        // A pinned subscription worker runs its exact model from the first turn;
        // an API route never takes a second model.
        let pinned = |billing| {
            Launch {
                ox: "ox".into(),
                path: "/usr/bin".into(),
                project: "/".into(),
                billing,
                session: Session::New("id".into()),
                permission_mode: Some("plan".into()),
                contract: None,
                model: Some("claude-fable-5-2".into()),
                effort: Some("high".into()),
                stock_clients: None,
            }
            .command()
            .unwrap()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
        };
        let sub = pinned(Billing::Subscription);
        let at = sub.iter().position(|a| a == "--model").unwrap();
        assert_eq!(sub[at + 1], "claude-fable-5-2");
        assert_eq!(sub[at - 1], "--subscription");
        let eff = sub.iter().position(|a| a == "--effort").unwrap();
        assert_eq!(sub[eff + 1], "high");
        let api = pinned(Billing::Api("alias".into()));
        assert_eq!(api.iter().filter(|a| *a == "--model").count(), 1);
        assert!(!api.iter().any(|a| a == "claude-fable-5-2"));
        let mode = args(Billing::Subscription, None);
        let at = mode.iter().position(|a| a == "--permission-mode").unwrap();
        assert_eq!(mode[at + 1], "acceptEdits");
    }
}
