//! Standalone OpenCode over OX's authenticated Messages gateway.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::net::Ipv4Addr;
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::signal::unix::{SignalKind, signal};

use crate::catalog::BundledModels;
use crate::provider::{CodeoxConfig, RelayError, SavedKeys, TOKEN_ENV};
use crate::{App, Catalog, MAX_REQUEST_BYTES, clients, random_token, serve, upstream_client};

const MESSAGES_SDK: &str = "@ai-sdk/anthropic";
const KEY_REFERENCE: &str = "{env:CODEOX_TOKEN}";
const RELAY_TOKEN_FILE: &str = ".ox-relay-token";
const TOOLS_TOKEN_FILE: &str = ".ox-tools-token";
/// Linux refuses one environment string above 128 KiB. Larger launch
/// configurations stay on disk and only the route goes through the environment.
const INLINE_CONFIG_LIMIT: usize = 96 * 1024;
const PRIVATE_SERVER_FLAG: &str = "--standalone";
const PROBE_LIMIT: Duration = Duration::from_secs(10);

pub(crate) mod hosted;

struct Gateway {
    relay: App,
    env_refs: BTreeSet<String>,
    token: String,
}

async fn load(
    home: &Path,
    refresh_catalog: bool,
    explicit_model: Option<&str>,
) -> Result<Gateway, RelayError> {
    let config_path = CodeoxConfig::path(home);
    let Some(config) = crate::load_config(&config_path)? else {
        return Err("no ox API provider configured for OpenCode\n  fix: ox setup".into());
    };
    let saved = SavedKeys::for_config(home, &config)?;
    let env = |name: &str| saved.get(name);
    let env_refs = config.env_refs();
    let token = random_token()?;
    let cache = if refresh_catalog {
        crate::model_cache::DiscoveryCache::Refresh(home)
    } else {
        crate::model_cache::DiscoveryCache::Use(home)
    };
    let mut relay = App::codeox_cached(
        config,
        BundledModels::default(),
        &token,
        upstream_client()?,
        MAX_REQUEST_BYTES,
        &env,
        None,
        Catalog::Shared,
        cache,
        explicit_model,
    )
    .await?;
    // OpenCode uses the Messages wire. Shared catalog discovery avoids the
    // stock Codex and Claude harness filters.
    relay.client_kind = clients::ClientKind::Claude;
    Ok(Gateway {
        relay,
        env_refs,
        token,
    })
}

pub(crate) async fn run(args: &[OsString], home: &Path) -> Result<u8, RelayError> {
    let lists_models = matches!(args, [subcommand] if subcommand == "models");
    // The answer is needed only once the gateway is ready, so ask meanwhile.
    let private_server = (!lists_models)
        .then(|| private_server_probe(args))
        .flatten()
        .map(|probe| tokio::spawn(accepts_private_server(probe)));
    let explicit_model = clients::explicit_model(args).and_then(|model| model.strip_prefix("ox/"));
    let Gateway {
        relay,
        env_refs,
        token,
    } = load(home, lists_models, explicit_model).await?;
    let available: BTreeSet<_> = relay
        .launch_models()
        .into_iter()
        .map(|(alias, _)| alias)
        .collect();
    if available.is_empty() {
        return Err(
            "no configured models are available to OpenCode\n  fix: ox doctor   (check provider keys and model listings)".into(),
        );
    }
    if lists_models {
        for alias in available {
            println!("ox/{alias}");
        }
        return Ok(0);
    }
    if let Some(alias) = clients::explicit_model(args).and_then(|model| model.strip_prefix("ox/")) {
        relay.prewarm(alias);
    }
    let favorites = crate::picker::read_favorites(home).unwrap_or_default();
    let default_model = favorites
        .iter()
        .map(String::as_str)
        .find(|alias| available.contains(alias))
        .or_else(|| available.first().copied())
        .expect("available aliases were checked above");
    let profile = clients::opencode_profile(home)?;
    let (listener, launch_config) =
        launch_config(&profile, &relay, &available, default_model, None, None).await?;
    // Stock commands that offer a private server otherwise share a background
    // service. That service outlives this launch and keeps its first gateway
    // address, so a later launch would reach a closed relay.
    let mut launch_args = Vec::with_capacity(args.len() + 1);
    if let Some(probe) = private_server
        && probe.await.unwrap_or(false)
    {
        launch_args.push(PRIVATE_SERVER_FLAG.into());
    }
    launch_args.extend_from_slice(args);
    let mut command = command(
        &launch_args,
        &profile,
        env_refs,
        Some(token),
        &launch_config,
    );
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut child = command
        .spawn()
        .map_err(|error| crate::client_launch_error("opencode", error))?;
    let cancelled = async {
        tokio::select! {
            _ = terminate.recv() => libc::SIGTERM,
            _ = interrupt.recv() => libc::SIGINT,
        }
    };
    tokio::select! {
        biased;
        signal = cancelled => {
            if let Some(pid) = child.id() {
                // SAFETY: this is our child and we have not reaped it.
                unsafe { libc::kill(pid as libc::pid_t, signal) };
            }
            // Allow the stock client to flush its session state before
            // reclaiming a child that did not act on the signal.
            match tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
                Ok(status) => { status?; }
                Err(_) => child.kill().await?,
            }
            Ok(128 + signal as u8)
        }
        status = child.wait() => {
            let status = status?;
            Ok(status.code().or_else(|| status.signal().map(|signal| 128 + signal)).unwrap_or(1) as u8)
        }
        result = serve(listener, Arc::new(relay)) => Err(result.unwrap_err().into()),
    }
}

/// The generated configuration for one launch. The directory holds the whole
/// document. `inline` repeats it for the source stock reads after the project.
pub(crate) struct LaunchConfig {
    dir: tempfile::TempDir,
    inline: String,
}

async fn launch_config(
    profile: &Path,
    relay: &App,
    available: &BTreeSet<&str>,
    default_model: &str,
    private_file_token: Option<&str>,
    tools: Option<&crate::opencode_host_protocol::Tools>,
) -> Result<(TcpListener, LaunchConfig), RelayError> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let dir = tempfile::Builder::new()
        .prefix(".ox-open-")
        .tempdir_in(profile.join("config"))?;
    let base_url = format!("http://{}/v1", listener.local_addr()?);
    let document = |key_reference: &str, key_env: &[&str]| {
        json!({
            "enabled_providers": ["ox"],
            "disabled_providers": [],
            "model": format!("ox/{default_model}"),
            "provider": {
                "ox": {
                    "id": "ox",
                    "name": "OX API",
                    "npm": MESSAGES_SDK,
                    "env": key_env,
                    "whitelist": available,
                    "blacklist": [],
                    "options": {
                        "baseURL": base_url,
                        "apiKey": key_reference,
                    },
                    "models": models(relay, available, key_reference),
                }
            },
        })
    };
    let (config, mut inline) = if let Some(token) = private_file_token {
        let token_file = dir.path().join(RELAY_TOKEN_FILE);
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&token_file)?
            .write_all(token.as_bytes())?;
        // A file reference is relative to the document that holds it. The
        // inline document has no directory, so it names the file in full.
        let token_file = token_file
            .to_str()
            .ok_or("the OpenCode profile path must be valid UTF-8")?
            .to_owned();
        (
            document(&format!("{{file:{RELAY_TOKEN_FILE}}}"), &[]),
            document(&format!("{{file:{token_file}}}"), &[]),
        )
    } else {
        let config = document(KEY_REFERENCE, &[TOKEN_ENV]);
        (config.clone(), config)
    };
    // The stock config directory holds the whole catalog on disk. OpenCode 1
    // merges it after the project config; OpenCode 2 merges it before. Both
    // read the inline document last, which keeps the managed API route
    // authoritative without disabling project settings.
    let mut config = config;
    if let Some(tools) = tools {
        let token_file = dir.path().join(TOOLS_TOKEN_FILE);
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&token_file)?
            .write_all(tools.token.as_bytes())?;
        let token_file = token_file
            .to_str()
            .ok_or("the OpenCode profile path must be valid UTF-8")?
            .to_owned();
        let socket = tools
            .socket
            .to_str()
            .ok_or("the OX host socket path must be valid UTF-8")?;
        let ox = std::env::current_exe()?;
        let ox = ox.to_str().ok_or("the OX path must be valid UTF-8")?;
        config["mcp"] = mcp_server(ox, socket, &format!("{{file:{TOOLS_TOKEN_FILE}}}"));
        inline["mcp"] = mcp_server(ox, socket, &format!("{{file:{token_file}}}"));
    }
    serde_json::to_writer(File::create(dir.path().join("opencode.json"))?, &config)?;
    let inline = inline_document(&mut inline)?;
    Ok((listener, LaunchConfig { dir, inline }))
}

/// The OX tools for a host-owned route: the same bridge to the session host an
/// Antigravity session uses. The credential stays in a private file, out of the
/// environment stock passes to the commands it runs.
fn mcp_server(ox: &str, socket: &str, token_reference: &str) -> Value {
    json!({
        crate::workers::SERVER: {
            "type": "local",
            "command": [ox, "--ox-antigravity-mcp-v1"],
            "environment": {
                "OX_HOST_LIFETIME_SOCKET": socket,
                "OX_HOST_HELPER_TOKEN": token_reference,
            },
            "enabled": true,
        }
    })
}

/// The document for the environment. A catalog too large for one environment
/// string stays on disk only. The route, the credential and the provider
/// choice still override the project.
fn inline_document(config: &mut Value) -> serde_json::Result<String> {
    let text = serde_json::to_string(config)?;
    if text.len() <= INLINE_CONFIG_LIMIT {
        return Ok(text);
    }
    if let Some(provider) = config["provider"]["ox"].as_object_mut() {
        provider.remove("models");
        provider.remove("whitelist");
    }
    serde_json::to_string(config)
}

fn command(
    args: &[OsString],
    profile: &Path,
    env_refs: BTreeSet<String>,
    token: Option<String>,
    launch_config: &LaunchConfig,
) -> Command {
    let mut command = Command::new("opencode");
    crate::exempt_loopback_proxy(&mut command);
    for name in env_refs {
        command.env_remove(name);
    }
    command
        .args(args)
        .kill_on_drop(true)
        .env("XDG_CACHE_HOME", profile.join("cache"))
        .env("XDG_CONFIG_HOME", profile.join("config"))
        .env("XDG_DATA_HOME", profile.join("data"))
        .env("XDG_STATE_HOME", profile.join("state"))
        .env_remove(TOKEN_ENV)
        .env("OPENCODE_CONFIG_DIR", launch_config.dir.path())
        .env("OPENCODE_CONFIG_CONTENT", &launch_config.inline)
        .env("OPENCODE_DISABLE_MODELS_FETCH", "1")
        .env_remove("OPENCODE_DB")
        .env_remove("OPENCODE_CONFIG")
        .env_remove(crate::daemon::KEY_ENV);
    if let Some(token) = token {
        command.env(TOKEN_ENV, token);
    }
    crate::host_lifetime::isolate_stock(&mut command);
    command
}

/// The arguments that ask stock for the help of the command the user chose,
/// or `None` when the user already chose which server to use. Stock parses its
/// own command line, so OX does not have to know its subcommands.
fn private_server_probe(args: &[OsString]) -> Option<Vec<OsString>> {
    let options = args
        .iter()
        .position(|arg| arg == "--")
        .map_or(args, |end| &args[..end]);
    if options.iter().any(|arg| {
        arg.to_str().is_some_and(|text| {
            text == PRIVATE_SERVER_FLAG || text == "--server" || text.starts_with("--server=")
        })
    }) {
        return None;
    }
    let mut probe = options.to_vec();
    probe.push("--help".into());
    Some(probe)
}

/// A help page offers the option when a line starts with it. Other options
/// mention it in their descriptions.
fn offers_private_server(help: &str) -> bool {
    help.lines().any(|line| {
        line.trim_start()
            .strip_prefix(PRIVATE_SERVER_FLAG)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t', ',', '=']))
    })
}

/// Reads the installed client's own help for the chosen command. The client
/// gets no provider key, relay credential or launch setting, and its home and
/// XDG roots are an empty temporary directory, so it touches no profile. A
/// client that cannot answer is launched as before.
async fn accepts_private_server(probe: Vec<OsString>) -> bool {
    let Ok(scratch) = tempfile::tempdir() else {
        return false;
    };
    let mut command = Command::new("opencode");
    command
        .args(probe)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .env_clear();
    for name in ["PATH", "TMPDIR"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    for name in [
        "HOME",
        "XDG_CACHE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
    ] {
        command.env(name, scratch.path());
    }
    match tokio::time::timeout(PROBE_LIMIT, command.output()).await {
        // OpenCode 1 prints help on stderr and OpenCode 2 on stdout.
        Ok(Ok(output)) => [output.stdout, output.stderr]
            .iter()
            .any(|text| offers_private_server(&String::from_utf8_lossy(text))),
        _ => false,
    }
}

fn models(relay: &App, available: &BTreeSet<&str>, key_reference: &str) -> Map<String, Value> {
    relay
        .visible_models()
        .filter_map(|entry| {
            let alias = entry["slug"].as_str()?;
            if !available.contains(alias) {
                return None;
            }
            let context = entry["context_window"].as_u64().unwrap_or(64_000);
            let output = entry["max_output_tokens"]
                .as_u64()
                .unwrap_or(crate::adapters::anthropic::DEFAULT_MAX_TOKENS.min(context));
            let image = entry["input_modalities"]
                .as_array()
                .is_some_and(|values| values.iter().any(|value| value == "image"));
            Some((
                alias.to_owned(),
                json!({
                    "id": alias,
                    "name": format!(
                        "{} · {}",
                        entry["display_name"].as_str()?,
                        entry["description"].as_str()?,
                    ),
                    "provider": {"npm": MESSAGES_SDK},
                    "headers": {"x-api-key": key_reference},
                    // OX's catalog excludes discovered models that declare
                    // no tool support. Static models inherit OX's tool policy.
                    "tool_call": true,
                    "attachment": image,
                    "modalities": {
                        "input": if image { vec!["text", "image"] } else { vec!["text"] },
                        "output": ["text"],
                    },
                    "limit": {"context": context, "output": output},
                }),
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(Into::into).collect()
    }

    // Lines copied from `opencode run --help` and `opencode serve --help` of
    // OpenCode 2.4.4, and from `opencode run --help` of OpenCode 1.19.5.
    const RUN_HELP_2: &str = "\
FLAGS
  --continue, -c            Continue the last session
  --auto                    Auto-approve permissions that are not explicitly denied

GLOBAL FLAGS
  --print-logs                                                        Print logs to stderr (server logs require --standalone)
  --standalone                                                        Run with a private server instead of the background service
  --server string                                                     Connect to a server URL instead of the background service
";
    const SERVE_HELP_2: &str = "\
FLAGS
  --hostname string
  --port integer

GLOBAL FLAGS
  --print-logs                                                        Print logs to stderr (server logs require --standalone)
";
    const RUN_HELP_1: &str = "\
Options:
  -h, --help         show help                                                             [boolean]
      --print-logs   print logs to stderr                                                  [boolean]
      --attach       attach to a running opencode server (e.g., http://localhost:4096)      [string]
";

    #[test]
    fn only_a_help_page_that_lists_the_option_offers_a_private_server() {
        assert!(offers_private_server(RUN_HELP_2));
        assert!(offers_private_server("--standalone"));
        // `serve` mentions the option in another option's description.
        assert!(!offers_private_server(SERVE_HELP_2));
        assert!(!offers_private_server(RUN_HELP_1));
        assert!(!offers_private_server(
            "  --standalone-mode   something else"
        ));
    }

    #[test]
    fn the_probe_asks_for_the_help_of_the_users_own_command() {
        assert_eq!(private_server_probe(&[]), Some(args(&["--help"])));
        assert_eq!(
            private_server_probe(&args(&["run", "--format", "json", "hi"])),
            Some(args(&["run", "--format", "json", "hi", "--help"]))
        );
        // Text after `--` is a prompt and never an option.
        assert_eq!(
            private_server_probe(&args(&["run", "--", "--server", "x"])),
            Some(args(&["run", "--help"]))
        );
    }

    #[test]
    fn the_users_own_server_choice_is_left_alone() {
        for chosen in [
            &["--standalone", "run", "hi"][..],
            &["run", "--standalone", "hi"],
            &["--server", "http://127.0.0.1:4096", "run", "hi"],
            &["run", "--server=http://127.0.0.1:4096", "hi"],
        ] {
            assert_eq!(private_server_probe(&args(chosen)), None, "{chosen:?}");
        }
    }

    #[test]
    fn a_catalog_too_large_for_the_environment_keeps_only_the_route_inline() {
        let document = |count: usize| {
            let models: Map<String, Value> = (0..count)
                .map(|index| {
                    let alias = format!("provider/model-{index}");
                    let model = json!({"id": alias, "name": "x".repeat(200)});
                    (alias, model)
                })
                .collect();
            json!({
                "enabled_providers": ["ox"],
                "model": "ox/provider/model-0",
                "provider": {"ox": {
                    "whitelist": models.keys().collect::<Vec<_>>(),
                    "options": {"baseURL": "http://127.0.0.1:4321/v1", "apiKey": KEY_REFERENCE},
                    "models": models,
                }},
            })
        };
        let mut small = document(3);
        let whole = serde_json::to_string(&small).unwrap();
        assert_eq!(inline_document(&mut small).unwrap(), whole);

        let mut large = document(1000);
        assert!(serde_json::to_string(&large).unwrap().len() > INLINE_CONFIG_LIMIT);
        let inline = inline_document(&mut large).unwrap();
        assert!(inline.len() < INLINE_CONFIG_LIMIT);
        let inline: Value = serde_json::from_str(&inline).unwrap();
        let provider = &inline["provider"]["ox"];
        assert!(provider.get("models").is_none() && provider.get("whitelist").is_none());
        assert_eq!(provider["options"]["baseURL"], "http://127.0.0.1:4321/v1");
        assert_eq!(provider["options"]["apiKey"], KEY_REFERENCE);
        assert_eq!(inline["enabled_providers"], json!(["ox"]));
        assert_eq!(inline["model"], "ox/provider/model-0");
    }
}
