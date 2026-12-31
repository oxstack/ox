//! Google's Antigravity CLI speaks ACP JSON-RPC over newline-delimited stdio.
use super::acp::{self, AcpSession};
use crate::runtime::RequestId;
use serde_json::Value;
use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    process::Command,
};

pub use acp::Event;

const AGENT_NAME: &str = "Antigravity";

pub struct Link(AcpSession);

/// Resolve before changing cwd so a checkout cannot supply the executable via a relative PATH.
pub fn executable(path: &OsStr) -> Option<PathBuf> {
    acp::resolve_executable("agy", path)
}

/// The stock CLI in `directory` with a session's environment and no arguments.
/// `extra_strip` holds the credential names OX manages
/// (`ports::ox::managed_credential_env_keys`); they are removed before the
/// stock-client environment options apply.
fn stock_command(
    path: &OsStr,
    directory: &Path,
    options: &crate::stock_options::Options,
    extra_strip: &[String],
) -> io::Result<Command> {
    let program = executable(path).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "Install the Google Antigravity CLI (agy) on this host",
        )
    })?;
    let mut command = Command::new(program);
    acp::strip_managed_env(&mut command);
    for key in extra_strip {
        command.env_remove(key);
    }
    options.apply_environment(&mut command)?;
    command.current_dir(directory).env("PATH", path);
    Ok(command)
}

/// Private turns never start the ACP store, its session index or its worker
/// gateway. Use a disposable agent definition, with independent permission
/// denials for clients that still register built-in tools in print mode.
pub(crate) fn configure_private_turn(
    cmd: &mut Command,
    temp: &Path,
    model: &str,
    instructions: &str,
) -> io::Result<()> {
    let root = temp.join(".agents");
    std::fs::create_dir_all(root.join("agents"))?;
    std::fs::write(
        root.join("agents/ox-review.md"),
        format!(
            "---\nname: ox-review\ndescription: Answer from supplied material only.\nexcludeDefaultComponents: true\ntools: []\n---\n{instructions}\n"
        ),
    )?;
    let hooks = serde_json::json!({"ox-review":{"PreToolUse":[{
        "matcher":".*", "hooks":[{"type":"command","command":r#"printf '%s' '{"decision":"deny","reason":"Text-only review"}'"#}]
    }]}});
    std::fs::write(root.join("hooks.json"), serde_json::to_vec(&hooks)?)?;
    cmd.args(["--agent", "ox-review"]);
    cmd.args([
                "--no-server",
                "--disable-slash-commands",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--settings",
                r#"{"toolPermission":"strict","permissions":{"deny":["read_file(*)","write_file(*)","read_url(*)","execute_url(*)","command(*)","mcp(*)"]}}"#,
            ]);
    if !model.is_empty() {
        cmd.args(["--model", model]);
    }
    Ok(())
}

fn command_with(
    path: &OsStr,
    project: &Path,
    yolo: bool,
    options: &crate::stock_options::Options,
    extra_strip: &[String],
) -> io::Result<Command> {
    let mut command = stock_command(path, project, options, extra_strip)?;
    command.arg("acp").args(&options.args);
    // Antigravity's bypass switch applies to the entire process, independently of its ACP mode.
    if yolo {
        command.arg("--dangerously-skip-permissions");
    }
    Ok(command)
}

/// The stock CLI with a session's environment, for one of its own headless
/// commands such as `/usage`. `extra_strip` is what a session launch strips
/// (`ports::ox::managed_credential_env_keys`). The caller adds the arguments.
/// `stock_clients` is the operator's options file (`stock_options::file`).
pub fn usage_command(
    path: &OsStr,
    directory: &Path,
    extra_strip: &[String],
    stock_clients: Option<&Path>,
) -> io::Result<Command> {
    let options = crate::stock_options::Options::load(stock_clients, "antigravity")?;
    stock_command(path, directory, &options, extra_strip)
}

impl Link {
    /// `stock_clients` is the operator's options file (`stock_options::file`);
    /// `None` launches `agy` without options.
    pub fn spawn(
        path: &OsStr,
        project: &Path,
        yolo: bool,
        extra_strip: &[String],
        stock_clients: Option<&Path>,
        deliver: impl Fn(Event) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let options = crate::stock_options::Options::load(stock_clients, "antigravity")?;
        let command = command_with(path, project, yolo, &options, extra_strip)?;
        Self::from_command(command, deliver)
    }

    pub fn spawn_acp_profile(
        profile: &acp::AcpProfile,
        name: &str,
        path: &OsStr,
        project: &Path,
        extra_strip: &[String],
        deliver: impl Fn(Event) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let spec = profile.to_process_spec(name, path, project, extra_strip)?;
        Ok(Self(AcpSession::spawn(&spec, deliver)?))
    }

    fn from_command(
        command: Command,
        deliver: impl Fn(Event) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        Ok(Self(AcpSession::from_command(
            AGENT_NAME, command, deliver,
        )?))
    }

    pub fn request(&self, id: i64, method: &str, params: Value) -> io::Result<()> {
        self.0.request(id, method, params)
    }

    pub fn notify(&self, method: &str, params: Value) -> io::Result<()> {
        self.0.notify(method, params)
    }

    pub fn reply(&self, id: &RequestId, result: Value) -> io::Result<()> {
        self.0.reply(id, result)
    }

    pub fn unsupported(&self, id: &RequestId) -> io::Result<()> {
        self.0.unsupported(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acp::{STDERR_LINE_CHARS, STDERR_LINES, read_bounded_stderr_line};
    use serde_json::json;
    use std::{io::BufReader, os::unix::fs::PermissionsExt, sync::mpsc, time::Duration};

    #[test]
    fn acp_subprocess_preserves_wire_order_and_request_ids() {
        let mut command = Command::new("python3");
        command.args([
            "-c",
            r#"
import json, os, sys
def receive():
    message = json.loads(sys.stdin.readline())
    assert message.pop('jsonrpc') == '2.0'
    return message
def send(**message):
    print(json.dumps(dict(jsonrpc='2.0', **message)), flush=True)

assert receive() == {'id': 42, 'method': 'initialize', 'params': {'protocolVersion': 1}}
send(id=42, result={'protocolVersion': 1})
send(id=11, method='terminal/create', params={})
assert receive() == {'id': 11, 'error': {'code': -32601, 'message': 'Method not found'}}
send(method='unused/notification', params={})
send(method='session/update', params={'sessionId': 's'})
send(id='ask:1', method='session/request_permission', params={'sessionId': 's'})
assert receive() == {'id': 'ask:1', 'result': {'outcome': {'outcome': 'selected', 'optionId': 'allow'}}}
assert receive() == {'method': 'session/cancel', 'params': {'sessionId': 's'}}
send(id=43, error={'code': -32000, 'message': 'Authentication required'})
print('Startup auth failed: login required', file=sys.stderr)
os._exit(29)
"#,
        ]);
        let (sender, receiver) = mpsc::channel();
        let link = Link::from_command(command, move |event| sender.send(event).unwrap()).unwrap();
        let next = || receiver.recv_timeout(Duration::from_secs(5)).unwrap();

        link.request(42, "initialize", json!({"protocolVersion": 1}))
            .unwrap();
        assert!(
            matches!(next(), Event::Reply { id: 42, result: Ok(value) } if value["protocolVersion"] == 1)
        );
        assert!(matches!(next(), Event::Update(params) if params["sessionId"] == "s"));
        let Event::Permission { id, params } = next() else {
            panic!("expected a permission request")
        };
        assert_eq!(id, RequestId::Text("ask:1".into()));
        assert_eq!(params["sessionId"], "s");
        link.reply(
            &id,
            json!({"outcome":{"outcome":"selected","optionId":"allow"}}),
        )
        .unwrap();
        link.notify("session/cancel", json!({"sessionId":"s"}))
            .unwrap();
        assert!(
            matches!(next(), Event::Reply { id: 43, result: Err(error) } if error == "Antigravity ACP error -32000: Authentication required")
        );
        assert!(
            matches!(next(), Event::Closed(reason) if reason == "Antigravity closed its output (exit status: 29)\nStartup auth failed: login required")
        );
    }

    #[test]
    fn stderr_capture_keeps_a_bounded_rolling_tail() {
        let mut command = Command::new("python3");
        command.args([
            "-c",
            r#"
import os, sys
for i in range(20):
    print(f"diag-{i:02d}-" + "x" * 600, file=sys.stderr)
os._exit(7)
"#,
        ]);
        let (sender, receiver) = mpsc::channel();
        let _link = Link::from_command(command, move |event| sender.send(event).unwrap()).unwrap();
        let Event::Closed(reason) = receiver.recv_timeout(Duration::from_secs(5)).unwrap() else {
            panic!("expected close event");
        };
        let mut lines = reason.lines();
        assert_eq!(
            lines.next(),
            Some("Antigravity closed its output (exit status: 7)")
        );
        let captured: Vec<&str> = lines.collect();
        assert_eq!(captured.len(), STDERR_LINES);
        assert!(captured[0].starts_with("diag-08-"));
        assert!(captured[STDERR_LINES - 1].starts_with("diag-19-"));
        assert!(
            captured
                .iter()
                .all(|line| line.chars().count() <= STDERR_LINE_CHARS)
        );
    }

    #[test]
    fn agy_inherits_host_env_strips_managed_keys_and_applies_stock_options() {
        let skipped = tempfile::tempdir().unwrap();
        let trusted = tempfile::tempdir().unwrap();
        std::fs::write(skipped.path().join("agy"), "no execute permission").unwrap();
        let binary = trusted.path().join("agy");
        std::fs::write(&binary, "executable placeholder").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::join_paths([Path::new("."), skipped.path(), trusted.path()]).unwrap();

        let managed_keys = vec![
            "CUSTOM_PROVIDER_SECRET".to_owned(),
            "SEARCH_SECRET_KEY".to_owned(),
        ];

        let options: crate::stock_options::Options = serde_json::from_value(json!({
            "args": ["--verbose"],
            "env": {
                "GOOGLE_CLOUD_PROJECT": "demo-proj",
                "GEMINI_API_KEY": "must-not-override"
            }
        }))
        .unwrap();
        let cmd = command_with(&path, skipped.path(), false, &options, &managed_keys).unwrap();
        assert_eq!(cmd.get_program(), binary);
        assert_eq!(cmd.get_current_dir(), Some(skipped.path()));
        assert!(cmd.get_args().eq(["acp", "--verbose"]));

        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(
            envs.contains(&(
                OsStr::new("GOOGLE_CLOUD_PROJECT"),
                Some(OsStr::new("demo-proj"))
            )),
            "{envs:?}"
        );
        for stripped in [
            "OX_HOST_LIFETIME_SOCKET",
            "OX_HOST_HELPER_TOKEN",
            "CODEOX_TOKEN",
            "OX_GATEWAY_KEY",
            "BRAVE_API_KEY",
            "GEMINI_API_KEY",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
            "CLAUDE_CODE_SESSIONS_OAUTH_TOKEN",
            "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
            "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
            "CLAUDE_CODE_GATEWAY_TOKEN",
            "ANTHROPIC_FOUNDRY_API_KEY",
            "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
            "ANTHROPIC_AWS_API_KEY",
            "AWS_BEARER_TOKEN_BEDROCK",
            "CUSTOM_PROVIDER_SECRET",
            "SEARCH_SECRET_KEY",
        ] {
            assert!(
                envs.contains(&(OsStr::new(stripped), None)),
                "{stripped} must be removed"
            );
        }
        for preserved in [
            "HTTPS_PROXY",
            "HTTP_PROXY",
            "NO_PROXY",
            "SSL_CERT_FILE",
            "SSH_AUTH_SOCK",
            "CARGO_HOME",
            "RUSTUP_HOME",
            "GOPATH",
            "KUBECONFIG",
            "DOCKER_HOST",
        ] {
            assert!(
                !envs.contains(&(OsStr::new(preserved), None)),
                "{preserved} must not be stripped"
            );
        }

        let bypass = command_with(
            &path,
            skipped.path(),
            true,
            &crate::stock_options::Options::default(),
            &[],
        )
        .unwrap();
        assert!(
            bypass
                .get_args()
                .eq(["acp", "--dangerously-skip-permissions"])
        );
    }

    #[test]
    fn bounded_stderr_tolerates_non_utf8_and_huge_lines() {
        let mut input = Vec::new();
        input.extend_from_slice(b"bad \xff\xfe bytes\n");
        input.extend_from_slice(&vec![b'a'; (16 * 1024) + 512]);
        input.extend_from_slice(b"\nafter\n");
        let mut reader = BufReader::new(input.as_slice());
        let mut raw = Vec::new();
        assert!(read_bounded_stderr_line(&mut reader, &mut raw));
        assert!(String::from_utf8_lossy(&raw).contains("bad "));
        assert!(read_bounded_stderr_line(&mut reader, &mut raw));
        assert_eq!(raw.len(), 16 * 1024);
        assert!(read_bounded_stderr_line(&mut reader, &mut raw));
        assert_eq!(raw, b"after\n");
        assert!(!read_bounded_stderr_line(&mut reader, &mut raw));
    }
}
