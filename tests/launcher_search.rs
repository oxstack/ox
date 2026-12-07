//! Launcher-level tests for the real `ox` binary.
//!
//! `provider add` and `doctor` are codeox subcommands, so they must be
//! dispatched before any client launch. Stub clients on `PATH` record the
//! arguments and environment without making upstream requests.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "common/executable.rs"]
mod executable;

const BRAVE_KEY: &str = "brave-test-key-must-not-leak";
const CLAUDE_DISCOVERY_ENV: &str = "CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY";

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).unwrap();
        let path = std::env::temp_dir().join(format!("codeox-{name}-{}", hex::encode(bytes)));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_ox")
}

fn base_env(command: &mut Command, home: &Path) {
    command
        .env("CODEX_HOME", home)
        .env("HOME", home)
        .env_remove("BRAVE_SEARCH_API_KEY")
        .env_remove("ALPHA_KEY")
        .env_remove("CODEOX_TOKEN")
        .env_remove(CLAUDE_DISCOVERY_ENV);
}

fn write_fake_client(dir: &Path, client: &str) {
    executable::write(
        &dir.join(client),
        r#"#!/bin/sh
if [ "$1" = "debug" ] && [ "$2" = "models" ]; then
  env > "$CAPTURE/bundled-env"
  printf '{"models":[]}'
  exit 0
fi
if [ "$3" = "auth" ] && [ "$4" = "status" ]; then
  printf '%s\n' "$FAKE_CLAUDE_STATUS"
  exit 0
fi
if [ "$3" = "login" ] && [ "$4" = "status" ]; then
  printf '%s\n' "$FAKE_CODEX_LOGIN_STATUS" >&2
  exit 0
fi
env > "$CAPTURE/run-env"
printf '%s\n' "$@" > "$CAPTURE/run-args"
exit 0
"#,
    );
}

fn write_codeox_config(home: &Path, search: bool) {
    let search = if search {
        "\n[search]\nenv_key = \"BRAVE_SEARCH_API_KEY\"\n"
    } else {
        ""
    };
    fs::write(
        home.join("codeox.toml"),
        format!(
            r#"[providers.alpha]
name = "Alpha"
base_url = "http://127.0.0.1:9/v1"
env_key = "ALPHA_KEY"
discovery = false

[[providers.alpha.models]]
id = "alpha-model"
{search}"#
        ),
    )
    .unwrap();
}

fn run_launcher(
    home: &Path,
    capture: &Path,
    fake_bin: &Path,
    env: &[(&str, &str)],
    args: &[&str],
) -> std::process::Output {
    let mut command = Command::new(binary());
    base_env(&mut command, home);
    command
        .env(
            "PATH",
            format!(
                "{}:{}",
                fake_bin.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("CAPTURE", capture);
    for (key, value) in env {
        command.env(key, value);
    }
    command.args(args);
    command.output().unwrap()
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

#[test]
fn version_is_available_without_a_home_or_stock_client() {
    let output = Command::new(binary())
        .env_clear()
        .arg("--version")
        .output()
        .expect("run ox --version");
    assert!(output.status.success());
    // Release builds compile in OX_BUILD_VERSION; see VERSION in src/main.rs.
    let version = match option_env!("OX_BUILD_VERSION") {
        Some(version) if !version.is_empty() => version,
        _ => env!("CARGO_PKG_VERSION"),
    };
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        format!("ox {version}")
    );
}

#[test]
fn setup_creates_the_shared_home_without_a_client_installed() {
    let home = TempDir::new("launcher-subcommands");
    let config_home = home.0.join("new-home");
    // Empty PATH to verify setup works without either client installed.
    let empty_path = TempDir::new("empty-path");
    let mut add = Command::new(binary());
    base_env(&mut add, &config_home);
    let add = add
        .env("PATH", &empty_path.0)
        .args([
            "setup",
            "acme",
            "--base-url",
            "https://api.example.com/v1",
            "--no-discovery",
            "--model",
            "acme-model",
        ])
        .output()
        .unwrap();
    assert!(
        add.status.success(),
        "setup failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let config = read(&config_home.join("codeox.toml"));
    assert!(config.contains("[providers.acme]"), "{config}");
    assert!(config.contains("id = \"acme-model\""), "{config}");
    assert!(
        !config.contains("acme_API_KEY") && !config.to_lowercase().contains("secret"),
        "provider add stores only a credential reference: {config}"
    );

    let mut doctor = Command::new(binary());
    base_env(&mut doctor, &config_home);
    let doctor = doctor
        .env("PATH", &empty_path.0)
        .env("ACME_API_KEY", "dummy-not-a-real-key")
        .arg("doctor")
        .output()
        .unwrap();
    assert!(
        doctor.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&doctor.stderr)
    );
    let report = String::from_utf8_lossy(&doctor.stdout);
    assert!(report.contains("acme"), "{report}");
    assert!(report.contains("ACME_API_KEY"), "{report}");
}

#[test]
fn first_run_and_help_work_with_only_native_codex_settings() {
    let home = TempDir::new("launcher-first-run");
    let empty_path = TempDir::new("launcher-no-clients");
    let native_config = home.0.join("config.toml");
    let original = "model_provider = \"openai\"\n";
    fs::write(&native_config, original).unwrap();

    let run = |args: &[&str]| {
        Command::new(binary())
            .env_clear()
            .env("HOME", &home.0)
            .env("CODEX_HOME", &home.0)
            .env("PATH", &empty_path.0)
            .args(args)
            .output()
            .unwrap()
    };
    let help = run(&["--help"]);
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Get started"));
    let bare = run(&[]);
    assert!(bare.status.success());
    assert_eq!(bare.stdout, help.stdout);

    for command in ["setup", "codex", "claude"] {
        let output = run(&[command, "--help"]);
        assert!(output.status.success(), "{command} --help");
        let usage = format!("ox {command}");
        assert!(String::from_utf8_lossy(&output.stdout).contains(&usage));
    }
    let setup = run(&["setup"]);
    assert!(setup.status.success());
    assert!(String::from_utf8_lossy(&setup.stdout).contains("--env-key"));
    for (topic, text) in [
        ("setup", "--env-key"),
        ("settings", "Settings → Remote access"),
        ("desktop", "Model Providers & Gateways"),
        ("share", "tailscale serve --bg"),
        ("t3", "Claude Agent SDK"),
        ("subscriptions", "ox login chatgpt"),
    ] {
        let output = Command::new(binary())
            .env_clear()
            .args(["help", topic])
            .output()
            .unwrap();
        assert!(output.status.success(), "ox help {topic}");
        assert!(String::from_utf8_lossy(&output.stdout).contains(text));
    }
    for command in ["codex", "claude"] {
        let missing_provider = run(&[command]);
        assert!(!missing_provider.status.success());
        assert!(String::from_utf8_lossy(&missing_provider.stderr).contains("Run `ox setup`"));
    }
    assert!(String::from_utf8_lossy(&run(&["doctor"]).stdout).contains("Run `ox setup`"));
    assert!(!home.0.join("codeox.toml").exists());
    assert_eq!(read(&native_config), original);
}

#[test]
fn native_sign_in_and_launch_use_stock_clients() {
    let home = TempDir::new("launcher-native-home");
    let capture = TempDir::new("launcher-native-capture");
    let fake_bin = TempDir::new("launcher-native-bin");
    write_fake_client(&fake_bin.0, "codex");
    write_fake_client(&fake_bin.0, "claude");
    let run = |args: &[&str], status: &str| {
        run_launcher(
            &home.0,
            &capture.0,
            &fake_bin.0,
            &[
                ("CLAUDE_CONFIG_DIR", home.0.to_str().unwrap()),
                ("FAKE_CODEX_LOGIN_STATUS", status),
                (
                    "FAKE_CLAUDE_STATUS",
                    r#"{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty"}"#,
                ),
                ("OPENAI_API_KEY", "must-not-use-api-key"),
                ("OPENAI_BASE_URL", "https://fixture-openai.invalid/v1"),
                ("OPENAI_API_BASE", "https://fixture-openai.invalid/v1"),
                ("ANTHROPIC_BASE_URL", "https://fixture-anthropic.invalid"),
                ("ANTHROPIC_AUTH_TOKEN", "fixture-gateway-value"),
                ("ANTHROPIC_PROFILE", "fixture-console-account"),
                ("CLAUDE_CODE_USE_BEDROCK", "1"),
            ],
            args,
        )
    };

    let auth = home.0.join("auth.json");
    fs::write(&auth, r#"{"OPENAI_API_KEY":"fixture-api-key"}"#).unwrap();
    let blocked = run(&["codex", "--chatgpt"], "API key configured");
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("Run ox login chatgpt"));
    assert!(!capture.0.join("run-args").exists());

    fs::write(
        &auth,
        r#"{"auth_mode":"chatgpt","tokens":{"access_token":"fixture-token"}}"#,
    )
    .unwrap();
    fs::write(
        home.0.join(".claude.json"),
        r#"{"oauthAccount":{"accountUuid":"fixture-account"}}"#,
    )
    .unwrap();
    let cases: &[(&[&str], &str)] = &[
        (
            &["login", "chatgpt", "--device-auth"],
            "-c\nmodel_provider=\"openai\"\nlogin\n--device-auth\n",
        ),
        (&["login", "claude"], "auth\nlogin\n--claudeai\n"),
        (
            &["codex", "--chatgpt", "resume"],
            "-c\nmodel_provider=\"openai\"\nresume\n",
        ),
        (&["claude", "--native", "--continue"], "--continue\n"),
        // A new Claude session gets a session ID OX knows before the first turn.
        (&["claude", "--subscription"], "--session-id\n{uuid}\n"),
        (
            &[
                "claude",
                "--model",
                "claude-fable-5-2",
                "-p",
                "Which model?",
            ],
            "--session-id\n{uuid}\n--model\nclaude-fable-5-2\n-p\nWhich model?\n",
        ),
        (
            &["claude", "--resume", "8d273b20-2f06-48cf-96c4-49052445898a"],
            "--resume\n8d273b20-2f06-48cf-96c4-49052445898a\n",
        ),
    ];
    for &(args, forwarded) in cases {
        let output = run(args, "Logged in using ChatGPT");
        assert!(output.status.success(), "{:?}", output.stderr);
        let mut received = read(&capture.0.join("run-args"));
        let subscription = args[0] == "claude" && args[1] != "--native";
        if subscription {
            let mut lines = received.splitn(3, '\n');
            assert_eq!(lines.next(), Some("--settings"));
            let overlay: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
            assert_eq!(overlay["env"]["ANTHROPIC_BASE_URL"], "");
            assert_eq!(overlay["apiKeyHelper"], "");
            received = lines.next().unwrap().to_owned();
        }
        if args[0] != "login" {
            let mut lines: Vec<_> = received.lines().collect();
            if args[0] == "codex" {
                assert_eq!(lines[2], "-c");
                assert!(lines[3].starts_with("mcp_servers.ox_workers.url=\"http://127.0.0.1:"));
                assert_eq!(
                    &lines[4..8],
                    &[
                        "-c",
                        "mcp_servers.ox_workers.bearer_token_env_var=\"OX_WORKER_SESSION\"",
                        "-c",
                        "mcp_servers.ox_workers.tool_timeout_sec=120"
                    ]
                );
                lines.drain(2..8);
            } else {
                assert_claude_memory_server(lines.remove(0));
            }
            received = format!("{}\n", lines.join("\n"));
        }
        match forwarded.split_once("{uuid}") {
            Some((before, after)) => {
                let id = received
                    .strip_prefix(before)
                    .and_then(|rest| rest.strip_suffix(after))
                    .unwrap_or_else(|| panic!("{received:?}"));
                assert!(is_uuid_v4(id), "{id}");
            }
            None => assert_eq!(received, forwarded),
        }
        let env = read(&capture.0.join("run-env"));
        if args == ["login", "claude"] || subscription {
            assert!(!env.contains("ANTHROPIC_BASE_URL="));
            assert!(!env.contains("ANTHROPIC_AUTH_TOKEN="));
            assert!(!env.contains("ANTHROPIC_PROFILE="));
            assert!(!env.contains("CLAUDE_CODE_USE_BEDROCK="));
        } else if args[0] == "codex" || args[1] == "chatgpt" {
            assert!(!env.contains("OPENAI_BASE_URL="));
            assert!(!env.contains("OPENAI_API_BASE="));
        }
    }
    assert!(!capture.0.join("bundled-env").exists());
    assert!(!home.0.join("codeox.toml").exists());
    // Configuring the session host still leaves both launchers on their saved subscriptions.
    let host_settings = "[host]\nallow_outside_workspace_preview = true\n";
    fs::write(home.0.join("codeox.toml"), host_settings).unwrap();
    for client in ["codex", "claude"] {
        let output = run(&[client], "Logged in using ChatGPT");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert_eq!(read(&home.0.join("codeox.toml")), host_settings);
    let codex = run(&["codex", "--chatgpt"], "Logged in using ChatGPT");
    assert!(codex.status.success());
    assert!(!read(&capture.0.join("run-env")).contains("must-not-use-api-key"));

    fs::write(
        home.0.join("config.toml"),
        "cli_auth_credentials_store = \"keyring\"\n",
    )
    .unwrap();
    let blocked = run(&["codex", "--chatgpt"], "API key configured");
    assert!(!blocked.status.success());
    let codex = run(&["codex", "--chatgpt"], "Logged in using ChatGPT");
    assert!(codex.status.success());
}

#[test]
fn launcher_registers_search_only_when_opted_in_and_strips_the_key() {
    let home = TempDir::new("launcher-search-home");
    let capture = TempDir::new("launcher-search-capture");
    let fake_bin = TempDir::new("launcher-search-bin");
    write_fake_client(&fake_bin.0, "codex");
    write_codeox_config(&home.0, true);

    let output = run_launcher(
        &home.0,
        &capture.0,
        &fake_bin.0,
        &[
            ("BRAVE_SEARCH_API_KEY", BRAVE_KEY),
            ("ALPHA_KEY", "alpha-secret"),
        ],
        &["exec", "--json", "reviewed handoff summary"],
    );
    assert!(
        output.status.success(),
        "launcher failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let args = read(&capture.0.join("run-args"));
    assert!(args.contains("exec\n"), "{args}");
    assert!(args.contains("--json\n"), "{args}");
    assert!(args.contains("reviewed handoff summary\n"), "{args}");
    assert!(
        args.contains("model_providers.codeox.supports_standalone_web_search=true"),
        "{args}"
    );
    assert!(
        args.contains("features.standalone_web_search=true"),
        "{args}"
    );
    assert!(args.contains("web_search=\"live\""), "{args}");
    assert!(args.contains("model_provider=\"codeox\""), "{args}");

    for env_file in ["run-env", "bundled-env"] {
        let env = read(&capture.0.join(env_file));
        assert!(
            !env.contains(BRAVE_KEY),
            "{env_file} must not carry the Brave key: {env}"
        );
        assert!(
            !env.contains("alpha-secret"),
            "{env_file} must not carry a vendor key"
        );
        if env_file == "run-env" {
            assert!(env.contains("CODEOX_TOKEN="), "{env_file}");
        }
    }

    // Without the credential reference, nothing standalone is advertised.
    let output = run_launcher(
        &home.0,
        &capture.0,
        &fake_bin.0,
        &[("ALPHA_KEY", "alpha-secret")],
        &["exec", "hi"],
    );
    assert!(output.status.success());
    let args = read(&capture.0.join("run-args"));
    assert!(!args.contains("standalone_web_search"), "{args}");
    assert!(!args.contains("web_search="), "{args}");
}

#[test]
fn launcher_never_widens_a_pinned_web_search_policy() {
    let home = TempDir::new("launcher-policy-home");
    let capture = TempDir::new("launcher-policy-capture");
    let fake_bin = TempDir::new("launcher-policy-bin");
    write_fake_client(&fake_bin.0, "codex");
    write_codeox_config(&home.0, true);
    fs::write(home.0.join("config.toml"), "web_search = \"cached\"\n").unwrap();

    let output = run_launcher(
        &home.0,
        &capture.0,
        &fake_bin.0,
        &[("BRAVE_SEARCH_API_KEY", BRAVE_KEY)],
        &["exec", "hi"],
    );
    assert!(
        output.status.success(),
        "launcher failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let args = read(&capture.0.join("run-args"));
    assert!(!args.contains("standalone_web_search"), "{args}");
    assert!(
        !args.contains("web_search="),
        "a pinned policy must not be rewritten: {args}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("pinned"), "{stderr}");
}

#[test]
fn claude_launcher_defaults_to_model_discovery_and_respects_opt_out() {
    let home = TempDir::new("launcher-claude-home");
    let capture = TempDir::new("launcher-claude-capture");
    let fake_bin = TempDir::new("launcher-claude-bin");
    write_fake_client(&fake_bin.0, "claude");
    write_codeox_config(&home.0, false);

    for (env, expected) in [
        ([("ALPHA_KEY", "alpha-secret")].as_slice(), "1"),
        (
            [("ALPHA_KEY", "alpha-secret"), (CLAUDE_DISCOVERY_ENV, "0")].as_slice(),
            "0",
        ),
    ] {
        let output = run_launcher(&home.0, &capture.0, &fake_bin.0, env, &["claude"]);
        assert!(
            output.status.success(),
            "launcher failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let env = read(&capture.0.join("run-env"));
        let entry = format!("{CLAUDE_DISCOVERY_ENV}={expected}");
        assert!(env.lines().any(|line| line == entry), "expected {entry}");
    }
}

#[test]
fn normal_codex_arguments_survive_unchanged() {
    let home = TempDir::new("launcher-args-home");
    let capture = TempDir::new("launcher-args-capture");
    let fake_bin = TempDir::new("launcher-args-bin");
    write_fake_client(&fake_bin.0, "codex");
    write_codeox_config(&home.0, false);

    let expected: Vec<OsString> = vec![
        "exec".into(),
        "--skip-git-repo-check".into(),
        "--model".into(),
        "alpha/alpha-model".into(),
        "keep this prompt".into(),
    ];
    let mut launcher = Command::new(binary());
    base_env(&mut launcher, &home.0);
    let output = launcher
        .env(
            "PATH",
            format!(
                "{}:{}",
                fake_bin.0.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("CAPTURE", &capture.0)
        .args(&expected)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "launcher failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let args = read(&capture.0.join("run-args"));
    let tail = args
        .lines()
        .skip_while(|line| *line != "exec")
        .collect::<Vec<_>>();
    assert_eq!(
        tail,
        expected
            .iter()
            .map(|arg| arg.to_str().unwrap())
            .collect::<Vec<_>>()
    );
}

#[test]
fn errors_name_the_problem_and_the_command_that_fixes_it() {
    let home = TempDir::new("launcher-errors-home");
    let empty_path = TempDir::new("launcher-errors-no-clients");
    let run = |args: &[&str]| {
        Command::new(binary())
            .env_clear()
            .env("HOME", &home.0)
            .env("CODEX_HOME", &home.0)
            .env("PATH", &empty_path.0)
            .args(args)
            .output()
            .unwrap()
    };
    let stderr =
        |output: &std::process::Output| String::from_utf8_lossy(&output.stderr).into_owned();

    let typo = run(&["docter"]);
    assert!(!typo.status.success());
    let text = stderr(&typo);
    assert!(text.contains("ox: unknown command \"docter\""), "{text}");
    assert!(text.contains("\n  fix: ox doctor"), "{text}");

    let topic = run(&["help", "desktp"]);
    assert!(!topic.status.success());
    assert!(
        stderr(&topic).contains("\n  fix: ox help desktop"),
        "{}",
        stderr(&topic)
    );

    let topic = run(&["help", "settngs"]);
    assert!(!topic.status.success());
    assert!(
        stderr(&topic).contains("\n  fix: ox help settings"),
        "{}",
        stderr(&topic)
    );

    write_codeox_config(&home.0, false);
    let missing_client = run(&["codex", "--model", "alpha/alpha-model"]);
    assert!(!missing_client.status.success());
    let text = stderr(&missing_client);
    assert!(text.contains("could not find `codex` on PATH"), "{text}");
    assert!(
        text.contains("\n  why: ox starts the stock Codex CLI"),
        "{text}"
    );
    assert!(text.contains("\n  fix: "), "{text}");

    let probe = run(&["doctor", "--live", "--provider", "alpah"]);
    assert!(!probe.status.success());
    let text = stderr(&probe);
    assert!(
        text.contains("provider \"alpah\" is not configured"),
        "{text}"
    );
    assert!(
        text.contains("\n  fix: ox doctor --live --provider alpha"),
        "{text}"
    );

    fs::write(home.0.join("codeox.toml"), "[providers.alpha\n").unwrap();
    let broken = run(&["claude"]);
    assert!(!broken.status.success());
    let text = stderr(&broken);
    assert!(text.contains("ox: could not parse codeox.toml"), "{text}");
    assert!(text.contains("\n  fix: ox doctor --fix"), "{text}");
    assert!(
        !text.contains('\x1b'),
        "piped errors have no colour: {text}"
    );
}

#[test]
fn streamed_claude_subscription_checks_stock_and_owns_routing_settings() {
    let home = TempDir::new("claude-home");
    let capture = TempDir::new("capture");
    let bin = TempDir::new("bin");
    write_fake_client(&bin.0, "claude");
    let run = |account: &str, args: &[&str]| {
        run_launcher(
            &home.0,
            &capture.0,
            &bin.0,
            &[
                ("FAKE_CLAUDE_STATUS", account),
                ("ANTHROPIC_API_KEY", "unrelated-key"),
                ("ANTHROPIC_PROFILE", "another-profile"),
            ],
            args,
        )
    };
    let stream = [
        "claude",
        "--subscription",
        "-p",
        "--input-format",
        "stream-json",
    ];
    let signed_out = run(
        r#"{"loggedIn":false,"authMethod":"none","apiProvider":"firstParty"}"#,
        &stream,
    );
    assert!(!signed_out.status.success());
    assert!(
        String::from_utf8_lossy(&signed_out.stderr)
            .contains("no Claude subscription sign-in found")
    );
    assert!(!capture.0.join("run-args").exists());
    for bad in [
        r#"{"startupPrompt":"Change auto-compaction to 400k?"}"#,
        r#"{"loggedIn":true,"authMethod":"api_key","apiProvider":"firstParty"}"#,
        r#"{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"bedrock"}"#,
        r#"{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty","apiKeySource":"apiKeyHelper"}"#,
    ] {
        let rejected = run(bad, &stream);
        assert!(!rejected.status.success());
        assert!(
            String::from_utf8_lossy(&rejected.stderr)
                .contains("did not confirm a Claude subscription")
        );
        assert!(!capture.0.join("run-args").exists());
    }
    let good = r#"{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty"}"#;
    assert!(run(good, &["login", "claude", "status"]).status.success());
    assert!(!capture.0.join("run-args").exists());
    let launched = run(good, &stream);
    assert!(launched.status.success(), "{:?}", launched.stderr);
    let args = read(&capture.0.join("run-args"));
    let mut parts = args.lines();
    assert_eq!(parts.next(), Some("--settings"));
    let overlay: serde_json::Value = serde_json::from_str(parts.next().unwrap()).unwrap();
    assert_eq!(overlay["apiKeyHelper"], "");
    assert_eq!(overlay["env"]["ANTHROPIC_API_KEY"], "");
    assert_eq!(overlay["env"]["ANTHROPIC_BASE_URL"], "");
    assert_claude_memory_server(parts.next().unwrap());
    assert_eq!(parts.next(), Some("--session-id"));
    assert!(is_uuid_v4(parts.next().unwrap()));
    assert_eq!(parts.collect::<Vec<_>>(), &stream[2..]);
    let env = read(&capture.0.join("run-env"));
    assert!(!env.contains("unrelated-key") && !env.contains("another-profile"));
}

#[test]
fn claude_subscription_preserves_default_and_custom_account_profiles() {
    let home = TempDir::new("claude-native-profile");
    let custom = TempDir::new("claude-custom-profile");
    let capture = TempDir::new("claude-profile-capture");
    let bin = TempDir::new("claude-profile-bin");
    // Model stock Claude's distinction between the default account marker in
    // HOME and the marker inside an explicitly selected config directory.
    fs::write(home.0.join(".claude.json"), "default-account").unwrap();
    fs::write(custom.0.join(".claude.json"), "custom-account").unwrap();
    executable::write(
        &bin.0.join("claude"),
        r#"#!/bin/sh
profile=${CLAUDE_CONFIG_DIR:-$HOME}
if [ ! -f "$profile/.claude.json" ]; then
  printf '%s\n' '{"loggedIn":false,"authMethod":"none","apiProvider":"firstParty"}'
  exit 1
fi
if [ "$3" = auth ] && [ "$4" = status ]; then
  printf '%s\n' '{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty"}'
  exit 0
fi
env > "$CAPTURE/run-env"
printf '%s\n' "$@" > "$CAPTURE/run-args"
"#,
    );
    for config_dir in [None, Some(""), custom.0.to_str()] {
        for args in [
            vec!["login", "claude", "status"],
            vec!["claude", "--subscription", "-p", "profile test"],
        ] {
            let mut command = Command::new(binary());
            base_env(&mut command, &home.0);
            command
                .env(
                    "PATH",
                    format!(
                        "{}:{}",
                        bin.0.display(),
                        std::env::var("PATH").unwrap_or_default()
                    ),
                )
                .env("CAPTURE", &capture.0)
                .env_remove("CLAUDE_CONFIG_DIR");
            if let Some(value) = config_dir {
                command.env("CLAUDE_CONFIG_DIR", value);
            }
            let output = command.args(&args).output().unwrap();
            assert!(output.status.success(), "{args:?}: {:?}", output);
            if args[0] == "login" {
                continue;
            }
            let argv = read(&capture.0.join("run-args"));
            let overlay: serde_json::Value =
                serde_json::from_str(argv.lines().nth(1).unwrap()).unwrap();
            let child_env = read(&capture.0.join("run-env"));
            if config_dir.is_some_and(|value| !value.is_empty()) {
                assert_eq!(
                    overlay["env"]["CLAUDE_CONFIG_DIR"],
                    custom.0.to_str().unwrap()
                );
                assert!(
                    child_env.lines().any(|line| {
                        line == format!("CLAUDE_CONFIG_DIR={}", custom.0.display())
                    })
                );
            } else {
                assert!(overlay["env"].get("CLAUDE_CONFIG_DIR").is_none());
                assert!(
                    !child_env
                        .lines()
                        .any(|line| line.starts_with("CLAUDE_CONFIG_DIR="))
                );
            }
        }
    }
}

fn assert_claude_memory_server(arg: &str) {
    let config: serde_json::Value =
        serde_json::from_str(arg.strip_prefix("--mcp-config=").unwrap()).unwrap();
    let server = &config["mcpServers"]["ox_workers"];
    assert!(
        server["url"]
            .as_str()
            .unwrap()
            .starts_with("http://127.0.0.1:")
    );
    assert_eq!(
        server["headers"]["Authorization"],
        "Bearer ${OX_WORKER_SESSION}"
    );
}

fn is_uuid_v4(id: &str) -> bool {
    let parts: Vec<&str> = id.split('-').collect();
    parts.iter().map(|p| p.len()).eq([8, 4, 4, 4, 12])
        && id
            .chars()
            .all(|c| c == '-' || c.is_ascii_digit() || ('a'..='f').contains(&c))
        && parts[2].starts_with('4')
        && parts[3].starts_with(['8', '9', 'a', 'b'])
}

#[test]
fn an_old_codex_fails_the_launch_with_the_floor_and_its_own_error() {
    let home = TempDir::new("launcher-old-codex-home");
    let capture = TempDir::new("launcher-old-codex-capture");
    let fake_bin = TempDir::new("launcher-old-codex-bin");
    executable::write(
        &fake_bin.0.join("codex"),
        "#!/bin/sh\n[ \"$1\" = --version ] && { echo 'codex-cli 0.98.0'; exit 0; }\necho \"error: unrecognized subcommand 'models'\" >&2\nexit 2\n",
    );
    write_codeox_config(&home.0, false);

    let output = run_launcher(
        &home.0,
        &capture.0,
        &fake_bin.0,
        &[("ALPHA_KEY", "alpha-secret")],
        &["exec", "hello"],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    // OX Desktop reads this first line to offer its Update button.
    assert!(
        stderr.starts_with("ox: Codex 0.98.0 is older than the required 0.171.0."),
        "{stderr}"
    );
    assert!(
        stderr.contains("unrecognized subcommand 'models'"),
        "{stderr}"
    );
    assert_eq!(stderr.matches("fix:").count(), 1, "{stderr}");
    // Without a terminal ox never asks to update.
    assert!(!stderr.contains("[Y/n]"), "{stderr}");
    assert!(!stderr.contains("alpha-secret"), "{stderr}");
}

#[test]
fn standalone_clients_share_memory_and_can_consult_an_installed_antigravity_model() {
    let bin = TempDir::new("agy-consult-bin");
    let home = TempDir::new("agy-consult-home");
    for client in ["claude", "codex"] {
        executable::write(
            &bin.0.join(client),
            include_str!("fixtures/antigravity_consult_client.py"),
        );
    }
    fs::write(
        home.0.join("auth.json"),
        r#"{"auth_mode":"chatgpt","tokens":{"access_token":"fixture-token"}}"#,
    )
    .unwrap();
    // A PATH containing only the clients and their interpreter has no worker provider.
    let python = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("python3"))
        .find(|path| path.is_absolute() && path.is_file())
        .unwrap();
    std::os::unix::fs::symlink(python, bin.0.join("python3")).unwrap();
    fs::create_dir(home.0.join("atlas")).unwrap();
    let scratch = home.0.join("thread");
    fs::create_dir(&scratch).unwrap();
    for args in [["claude", "--native"], ["codex", "--chatgpt"]] {
        let mut command = Command::new(binary());
        command.env_clear();
        if args[0] == "codex" {
            command.env("OX_MEMORY_AUTO_LEARN", "0");
        }
        let output = command
            .args(args)
            .current_dir(&scratch)
            .env("HOME", &home.0)
            .env("CODEX_HOME", &home.0)
            .env("PATH", &bin.0)
            .env("FIXTURE_MEMORY_ONLY", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    executable::write(
        &bin.0.join("agy"),
        r#"#!/usr/bin/env python3
import json, os, sys
args = sys.argv[1:]
assert "OX_WORKER_SESSION" not in os.environ and "GOOGLE_API_KEY" not in os.environ
assert os.getcwd() != os.environ["HOME"]
if args == ["models"]:
    print("gemini-4-neon-high    Gemini 4 Neon (High)")
    print("gemini-4-carbon-low   Gemini 4 Carbon (Low)")
    sys.exit()
model = args[args.index("--model") + 1]
assert "--disable-slash-commands" in args
if os.path.exists(os.path.join(os.environ["HOME"], "expect-host-policy")):
    assert "--settings" not in args
else:
    assert json.loads(args[args.index("--settings") + 1])["toolPermission"] == "strict"
message, = sys.stdin.readlines()
assert json.loads(message)["message"]["content"] == "Review this design.\nUse two bullets."
if model == "missing":
    print(json.dumps({"event":"result","result":{"status":"ERROR","error":"unknown model"}}))
    sys.exit(1)
assert model == "gemini-4-neon-high"
print(json.dumps({"event":"init","init":{"model":model}}))
print(json.dumps({"event":"result","result":{"status":"SUCCESS","response":"Consider keyboard navigation."}}))
"#,
    );
    for args in [["claude", "--native"], ["codex", "--chatgpt"]] {
        let mut command = Command::new(binary());
        command.env_clear();
        if args[0] == "codex" {
            fs::write(home.0.join("expect-host-policy"), "").unwrap();
            command.env("OX_ANTIGRAVITY_REVIEW_PERMISSIONS", "host");
        }
        let output = command
            .args(args)
            .current_dir(&home.0)
            .env("HOME", &home.0)
            .env("CODEX_HOME", &home.0)
            .env("GOOGLE_API_KEY", "fixture-must-not-leak")
            .env("PATH", format!("{}:/usr/bin:/bin", bin.0.display()))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
