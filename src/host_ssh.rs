//! Remote host bootstrap and auto-pairing over standard `ssh` (`ox host ssh <target>`).
//!
//! Connects once over OpenSSH to verify or install `ox` and `ox-host` via the
//! official SHA-256-verified `install.sh --host` script, ensures the remote
//! session host is running, issues a one-time `ox host pair` invitation over
//! the encrypted SSH stdout pipe, and redeems that invitation locally over an
//! anonymous stdin pipe to `ox-host` so subsequent traffic uses OX's E2EE Iroh
//! QUIC transport.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};

use serde::Deserialize;

use crate::provider::RelayError;

pub(crate) const DEFAULT_INSTALL_URL: &str =
    "https://raw.githubusercontent.com/oxstack/ox/main/install.sh";
const MAX_SSH_OUTPUT_BYTES: usize = 256 * 1024;
const NO_INSTALL_EXIT_CODE: i32 = 42;

pub(crate) const USAGE: &str = "\
Usage: ox host ssh <user@host> [options]

Bootstrap (if needed) and pair a remote OX host over SSH, then switch to
accountless E2EE Iroh QUIC transport.

Options:
  -p, --port <N>           SSH port (1-65535)
  --name <label>           Set the remote host's display name (`ox host name`)
  --worker-host            Grant worker launches from this computer (`--worker-host`)
  --commands               Grant unattended linked-host shell commands (`--commands`)
  --terminal               Grant remote terminal access (`--terminal`)
  --dev                    Use the rolling dev pre-release channel when installing
  --stable                 Use the stable release channel when installing
  --install-url <url>      Override the remote `install.sh` URL (for mirrors or tests)
  --no-install             Fail clearly if `ox` and `ox-host` are missing on the remote
  --dry-run                Print the planned SSH and pairing steps without connecting
  -h, --help               Show this usage guide";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Channel {
    Stable,
    Dev,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SshOptions {
    pub(crate) target: String,
    pub(crate) port: Option<u16>,
    pub(crate) name: Option<String>,
    pub(crate) worker_host: bool,
    pub(crate) commands: bool,
    pub(crate) terminal: bool,
    pub(crate) channel: Option<Channel>,
    pub(crate) install_url: Option<String>,
    pub(crate) install_base_url: Option<String>,
    pub(crate) allow_unsigned: bool,
    pub(crate) no_install: bool,
    pub(crate) dry_run: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RemoteBootstrapOutput {
    pub(crate) invitation_url: String,
    pub(crate) canonical_iroh_origin: String,
    pub(crate) iroh_prefix: String,
    pub(crate) remote_name: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct RedeemedHost {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) origin: String,
    #[serde(default)]
    pub(crate) device_paired: bool,
    #[serde(default)]
    pub(crate) host_linked: bool,
    #[serde(default)]
    pub(crate) notice: Option<String>,
}

/// Escape an arbitrary string as a single-quoted POSIX `sh` literal (`'...'`).
/// Embedded single quotes become `'\''`. NUL bytes are rejected because POSIX
/// process arguments and shell strings cannot represent them.
pub(crate) fn posix_quote(value: &str) -> Result<String, RelayError> {
    if value.contains('\0') {
        return Err("Shell arguments cannot contain NUL bytes.".into());
    }
    Ok(format!("'{}'", value.replace('\'', "'\\''")))
}

pub(crate) fn validate_target(raw: &str) -> Result<String, RelayError> {
    if raw.is_empty() {
        return Err("Provide an SSH target such as user@host.".into());
    }
    if raw.starts_with('-') {
        return Err(format!(
            "Invalid SSH target {raw:?}: target cannot start with '-' (option injection refused)."
        )
        .into());
    }
    if raw.len() > 256 {
        return Err("SSH target must be at most 256 bytes.".into());
    }
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("SSH target cannot contain whitespace or control characters.".into());
    }
    if raw == "@" || raw.starts_with('@') || raw.ends_with('@') {
        return Err(format!("Invalid SSH target {raw:?}: expected [user@]host.").into());
    }
    Ok(raw.to_owned())
}

pub(crate) fn validate_name(raw: &str) -> Result<String, RelayError> {
    if raw.chars().any(|c| c.is_control()) {
        return Err("Host name cannot contain control characters.".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Provide a non-empty host name after --name.".into());
    }
    if trimmed.chars().count() > 128 {
        return Err("Host name must be at most 128 characters.".into());
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn validate_url(raw: &str, source: &str) -> Result<String, RelayError> {
    if raw.is_empty() || raw.len() > 2048 {
        return Err(format!("{source} must be a non-empty URL of up to 2048 bytes.").into());
    }
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!("{source} cannot contain whitespace or control characters.").into());
    }
    if !(raw.starts_with("https://") || raw.starts_with("http://") || raw.starts_with("file:///")) {
        return Err(format!("{source} must start with https://, http://, or file:///.").into());
    }
    Ok(raw.to_owned())
}

fn parse_port(raw: &str) -> Result<u16, RelayError> {
    let port: u16 =
        raw.parse().ok().filter(|&p| p > 0).ok_or_else(|| {
            format!("Invalid SSH port {raw:?}: expected an integer from 1 to 65535.")
        })?;
    Ok(port)
}

pub(crate) fn parse_args(args: &[OsString]) -> Result<Option<SshOptions>, RelayError> {
    let install_base = std::env::var("OX_INSTALL_BASE_URL").ok();
    let allow_unsigned = std::env::var("OX_ALLOW_UNSIGNED").ok();
    parse_args_with_env(args, install_base.as_deref(), allow_unsigned.as_deref())
}

pub(crate) fn parse_args_with_env(
    args: &[OsString],
    install_base_env: Option<&str>,
    allow_unsigned_env: Option<&str>,
) -> Result<Option<SshOptions>, RelayError> {
    let words: Vec<&str> = args
        .iter()
        .map(|arg| arg.to_str().ok_or("SSH arguments must be valid UTF-8."))
        .collect::<Result<_, _>>()?;
    if words.is_empty() {
        return Err(USAGE.into());
    }
    let mut target: Option<String> = None;
    let mut port: Option<u16> = None;
    let mut name: Option<String> = None;
    let mut worker_host = false;
    let mut commands = false;
    let mut terminal = false;
    let mut channel: Option<Channel> = None;
    let mut install_url: Option<String> = None;
    let mut no_install = false;
    let mut dry_run = false;

    let mut idx = 0;
    while idx < words.len() {
        let word = words[idx];
        idx += 1;
        match word {
            "-h" | "--help" => return Ok(None),
            "--worker-host" => worker_host = true,
            "--commands" => commands = true,
            "--terminal" => terminal = true,
            "--no-install" => no_install = true,
            "--dry-run" => dry_run = true,
            "--dev" => {
                if channel == Some(Channel::Stable) {
                    return Err("Choose either --dev or --stable, not both.".into());
                }
                channel = Some(Channel::Dev);
            }
            "--stable" => {
                if channel == Some(Channel::Dev) {
                    return Err("Choose either --dev or --stable, not both.".into());
                }
                channel = Some(Channel::Stable);
            }
            "-p" | "--port" => {
                if port.is_some() {
                    return Err("Specify --port at most once.".into());
                }
                let val = words
                    .get(idx)
                    .copied()
                    .ok_or("Provide a port number after --port.")?;
                idx += 1;
                port = Some(parse_port(val)?);
            }
            _ if word.starts_with("--port=") => {
                if port.is_some() {
                    return Err("Specify --port at most once.".into());
                }
                port = Some(parse_port(&word["--port=".len()..])?);
            }
            _ if word.starts_with("-p") && word.len() > 2 && !word.starts_with("--") => {
                if port.is_some() {
                    return Err("Specify --port at most once.".into());
                }
                port = Some(parse_port(&word[2..])?);
            }
            "--name" => {
                if name.is_some() {
                    return Err("Specify --name at most once.".into());
                }
                let val = words
                    .get(idx)
                    .copied()
                    .ok_or("Provide a label after --name.")?;
                idx += 1;
                name = Some(validate_name(val)?);
            }
            _ if word.starts_with("--name=") => {
                if name.is_some() {
                    return Err("Specify --name at most once.".into());
                }
                name = Some(validate_name(&word["--name=".len()..])?);
            }
            "--install-url" => {
                if install_url.is_some() {
                    return Err("Specify --install-url at most once.".into());
                }
                let val = words
                    .get(idx)
                    .copied()
                    .ok_or("Provide a URL after --install-url.")?;
                idx += 1;
                install_url = Some(validate_url(val, "--install-url")?);
            }
            _ if word.starts_with("--install-url=") => {
                if install_url.is_some() {
                    return Err("Specify --install-url at most once.".into());
                }
                install_url = Some(validate_url(
                    &word["--install-url=".len()..],
                    "--install-url",
                )?);
            }
            _ if word.starts_with('-') => {
                if target.is_none() && (word.starts_with("-o") || word.contains('=')) {
                    // Explicit diagnostic for attempted SSH option injection in target position.
                    let _ = validate_target(word)?;
                }
                return Err(format!("Unknown option {word:?}.\n\n{USAGE}").into());
            }
            positional => {
                if target.is_some() {
                    return Err(
                        format!("Unexpected extra argument {positional:?}.\n\n{USAGE}").into(),
                    );
                }
                target = Some(validate_target(positional)?);
            }
        }
    }

    let Some(target) = target else {
        return Err(format!("Provide an SSH target <user@host>.\n\n{USAGE}").into());
    };
    let install_base_url = match install_base_env.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(validate_url(raw, "OX_INSTALL_BASE_URL")?),
        None => None,
    };
    let allow_unsigned = allow_unsigned_env
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));

    Ok(Some(SshOptions {
        target,
        port,
        name,
        worker_host,
        commands,
        terminal,
        channel,
        install_url,
        install_base_url,
        allow_unsigned,
        no_install,
        dry_run,
    }))
}

pub(crate) fn build_remote_script(opts: &SshOptions) -> Result<String, RelayError> {
    let mut script = String::from(
        "set -eu\n\
         PATH=\"${HOME:+$HOME/.local/bin:}/usr/local/bin:/opt/homebrew/bin:$PATH\"\n\
         export PATH\n\
         if ! command -v ox >/dev/null 2>&1 || ! command -v ox-host >/dev/null 2>&1; then\n",
    );
    if opts.no_install {
        script.push_str(&format!(
            "  echo 'ox: ox and ox-host are not installed on this remote host (--no-install was set).' >&2\n\
             exit {NO_INSTALL_EXIT_CODE}\n"
        ));
    } else {
        let url = opts.install_url.as_deref().unwrap_or(DEFAULT_INSTALL_URL);
        let quoted_url = posix_quote(url)?;
        let mut flags = vec!["--host"];
        match opts.channel {
            Some(Channel::Dev) => flags.push("--dev"),
            Some(Channel::Stable) => flags.push("--stable"),
            None => {}
        }
        if opts.allow_unsigned {
            flags.push("--allow-unsigned");
        }
        let flags_str = flags.join(" ");
        if let Some(base) = &opts.install_base_url {
            let quoted_base = posix_quote(base)?;
            script.push_str(&format!(
                "  OX_INSTALL_BASE_URL={quoted_base}\n\
                 export OX_INSTALL_BASE_URL\n"
            ));
        }
        script.push_str(&format!(
            "  install_url={quoted_url}\n\
             case \"$install_url\" in\n\
               file:///*)\n\
                 local_installer=\"${{install_url#file://}}\"\n\
                 [ -f \"$local_installer\" ] || {{ echo \"ox: installer not found at $local_installer\" >&2; exit 1; }}\n\
                 sh \"$local_installer\" {flags_str} >&2\n\
                 ;;\n\
               *)\n\
                 if command -v curl >/dev/null 2>&1; then\n\
                   curl -fsSL \"$install_url\" | sh -s -- {flags_str} >&2\n\
                 elif command -v wget >/dev/null 2>&1; then\n\
                   wget -qO- \"$install_url\" | sh -s -- {flags_str} >&2\n\
                 else\n\
                   echo 'ox: install curl or wget on the remote host, then try again.' >&2\n\
                   exit 1\n\
                 fi\n\
                 ;;\n\
             esac\n"
        ));
    }
    script.push_str(
        "fi\n\
         if ! ox host status 2>/dev/null | grep -q '^OX host: running'; then\n\
           ox host install >&2 || true\n\
         fi\n",
    );
    if let Some(name) = &opts.name {
        let quoted_name = posix_quote(name)?;
        script.push_str(&format!("ox host name {quoted_name} >/dev/null\n"));
    }
    script.push_str(
        "printf 'OX_REMOTE_NAME=%s\\n' \"$(ox host name 2>/dev/null | head -n 1 || true)\"\n",
    );
    script.push_str(&remote_pair_command(opts));
    script.push('\n');
    Ok(script)
}

fn remote_pair_command(opts: &SshOptions) -> String {
    let mut cmd = String::from("ox host pair");
    if opts.terminal {
        cmd.push_str(" --terminal");
    }
    if opts.worker_host {
        cmd.push_str(" --worker-host");
    }
    if opts.commands {
        cmd.push_str(" --commands");
    }
    cmd
}

pub(crate) fn build_ssh_args(opts: &SshOptions) -> Result<Vec<String>, RelayError> {
    let _ = validate_target(&opts.target)?;
    let script = build_remote_script(opts)?;
    let remote_cmd = format!("sh -c {}", posix_quote(&script)?);
    let mut argv = Vec::with_capacity(5);
    if let Some(port) = opts.port {
        argv.push("-p".to_owned());
        argv.push(port.to_string());
    }
    argv.push("--".to_owned());
    argv.push(opts.target.clone());
    argv.push(remote_cmd);
    Ok(argv)
}

pub(crate) fn enabled_grants(opts: &SshOptions) -> Vec<&'static str> {
    let mut grants = vec!["device"];
    if opts.terminal {
        grants.push("terminal");
    }
    if opts.worker_host {
        grants.push("worker-host");
    }
    if opts.commands {
        grants.push("commands");
    }
    grants
}

pub(crate) fn format_dry_run(opts: &SshOptions) -> Result<String, RelayError> {
    let _ = build_ssh_args(opts)?;
    let port_note = opts
        .port
        .map_or_else(String::new, |port| format!(" -p {port}"));
    let install_step = if opts.no_install {
        "require `ox` and `ox-host` already installed (--no-install)".to_owned()
    } else {
        let url = opts.install_url.as_deref().unwrap_or(DEFAULT_INSTALL_URL);
        let channel = match opts.channel {
            Some(Channel::Dev) => " --dev",
            Some(Channel::Stable) => " --stable",
            None => "",
        };
        let unsigned = if opts.allow_unsigned {
            " --allow-unsigned"
        } else {
            ""
        };
        let base = opts
            .install_base_url
            .as_deref()
            .map_or_else(String::new, |b| format!(" (OX_INSTALL_BASE_URL={b})"));
        format!(
            "if `ox` or `ox-host` is missing, run `{url}` with `--host{channel}{unsigned}`{base}"
        )
    };
    let name_step = match &opts.name {
        Some(label) => format!(
            "ensure `ox-host` is running, set `ox host name {}`, and issue `{}` over SSH stdout",
            posix_quote(label)?,
            remote_pair_command(opts)
        ),
        None => format!(
            "ensure `ox-host` is running and issue `{}` over SSH stdout",
            remote_pair_command(opts)
        ),
    };
    let redeem_roles = if opts.worker_host || opts.commands {
        "device pairing + local ox-host worker/command link"
    } else {
        "device pairing"
    };
    let grants = enabled_grants(opts).join(", ");
    Ok(format!(
        "Dry run: ox host ssh {}\n\
         1. Connect via `ssh{port_note} -- {} sh -c '<bootstrap>'`\n\
         2. Remote probe: {install_step}\n\
         3. Remote pair: {name_step} (grants: {grants})\n\
         4. Local redeem: pipe invitation via stdin to `ox-host redeem --stdin --json` ({redeem_roles})",
        opts.target, opts.target
    ))
}

fn redact_pairing_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(idx) = rest.find("#pair=") {
        out.push_str(&rest[..idx]);
        out.push_str("#pair=[REDACTED]");
        let after = &rest[idx + "#pair=".len()..];
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '>'))
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

fn parse_invitation_token(candidate: &str) -> Option<(String, String, String)> {
    let trimmed = candidate
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | ',' | '.'));
    let (scheme_and_key, pair_code) = trimmed.split_once("#pair=")?;
    if pair_code.is_empty()
        || pair_code
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let without_slash = scheme_and_key.trim_end_matches('/');
    let key = without_slash
        .strip_prefix("iroh://")
        .or_else(|| without_slash.strip_prefix("ox://"))
        .or_else(|| without_slash.strip_prefix("oxe://"))?;
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let lower_key = key.to_ascii_lowercase();
    let canonical_origin = format!("iroh://{lower_key}");
    let prefix = format!("iroh://{}…", &lower_key[..16]);
    Some((trimmed.to_owned(), canonical_origin, prefix))
}

pub(crate) fn parse_remote_output(stdout: &str) -> Result<RemoteBootstrapOutput, RelayError> {
    let mut remote_name: Option<String> = None;
    let mut found: Option<(String, String, String)> = None;

    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(raw_name) = trimmed.strip_prefix("OX_REMOTE_NAME=") {
            let cleaned: String = raw_name
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(128)
                .collect();
            if !cleaned.is_empty() {
                remote_name = Some(cleaned);
            }
            continue;
        }
        if trimmed.starts_with('{')
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
        {
            if remote_name.is_none()
                && let Some(n) = val["name"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                remote_name = Some(n.chars().filter(|c| !c.is_control()).take(128).collect());
            }
            for field in ["url", "invitation"] {
                if let Some(url) = val[field].as_str()
                    && let Some(parsed) = parse_invitation_token(url)
                {
                    found = Some(parsed);
                    break;
                }
            }
        }
        if found.is_none() {
            for token in trimmed.split_whitespace() {
                if let Some(parsed) = parse_invitation_token(token) {
                    found = Some(parsed);
                    break;
                }
            }
        }
    }

    let Some((invitation_url, canonical_iroh_origin, iroh_prefix)) = found else {
        let preview = redact_pairing_secrets(stdout.trim());
        let detail = if preview.is_empty() {
            "remote `ox host pair` produced no invitation output.".to_owned()
        } else {
            format!(
                "remote `ox host pair` did not return a valid `iroh://` or `ox://` invitation: {preview}"
            )
        };
        return Err(detail.into());
    };

    Ok(RemoteBootstrapOutput {
        invitation_url,
        canonical_iroh_origin,
        iroh_prefix,
        remote_name,
    })
}

fn run_remote_ssh(opts: &SshOptions) -> Result<RemoteBootstrapOutput, RelayError> {
    let ssh_args = build_ssh_args(opts)?;
    let mut child = Command::new("ssh")
        .args(&ssh_args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                RelayError::from(
                    "Could not find `ssh` on PATH. Install an OpenSSH client and try again.",
                )
            } else {
                RelayError::from(format!("Could not start `ssh`: {err}"))
            }
        })?;

    let mut stdout_pipe = child.stdout.take().expect("piped ssh stdout");
    let mut raw_output = Vec::new();
    (&mut stdout_pipe)
        .take(MAX_SSH_OUTPUT_BYTES as u64 + 1)
        .read_to_end(&mut raw_output)?;
    let status = child.wait()?;
    if raw_output.len() > MAX_SSH_OUTPUT_BYTES {
        return Err("Remote SSH bootstrap output exceeded 256 KiB.".into());
    }
    if !status.success() {
        if opts.no_install && status.code() == Some(NO_INSTALL_EXIT_CODE) {
            return Err(format!(
                "`ox` and `ox-host` are not installed on {} (--no-install was specified).\n  fix: ox host ssh {}",
                opts.target, opts.target
            )
            .into());
        }
        return Err(format!("Remote SSH bootstrap on {} failed ({status}).", opts.target).into());
    }
    let text = String::from_utf8_lossy(&raw_output);
    parse_remote_output(&text)
}

fn redeem_locally(invitation_url: &str, opts: &SshOptions) -> Result<RedeemedHost, RelayError> {
    let ox_host = crate::desktop_launch::companion("ox-host")?;
    let mut cmd = Command::new(&ox_host);
    cmd.args(["redeem", "--stdin", "--json"]);
    if opts.worker_host || opts.commands {
        cmd.arg("--link-host");
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|err| {
        RelayError::from(format!("Could not launch {}: {err}", ox_host.display()))
    })?;
    {
        let mut stdin = child.stdin.take().expect("piped ox-host stdin");
        stdin.write_all(invitation_url.as_bytes())?;
        stdin.write_all(b"\n")?;
        stdin.flush()?;
    }
    let output = child.wait_with_output()?;
    if !output.status.success() {
        let stderr = redact_pairing_secrets(String::from_utf8_lossy(&output.stderr).trim());
        let msg = if stderr.is_empty() {
            format!("Local pairing redemption failed ({}).", output.status)
        } else {
            format!("Local pairing redemption failed: {stderr}")
        };
        return Err(msg.into());
    }
    let receipt: RedeemedHost = serde_json::from_slice(&output.stdout).map_err(|err| {
        RelayError::from(format!(
            "Could not parse local pairing confirmation from {}: {err}",
            ox_host.display()
        ))
    })?;
    Ok(receipt)
}

pub(crate) fn format_summary(
    opts: &SshOptions,
    remote: &RemoteBootstrapOutput,
    redeemed: &RedeemedHost,
) -> String {
    let host_name = opts
        .name
        .as_deref()
        .or(remote.remote_name.as_deref())
        .or_else(|| (!redeemed.name.trim().is_empty()).then_some(redeemed.name.trim()))
        .unwrap_or(&opts.target);
    let grants = enabled_grants(opts).join(", ");
    let next_step = if opts.worker_host {
        "ox worker hosts"
    } else if opts.commands {
        "ox host devices"
    } else {
        "ox desktop ."
    };
    let mut summary = format!(
        "Paired remote host {host_name}\n\
         Address     {} ({})\n\
         Grants      {grants}\n\
         Transport   E2EE Iroh QUIC\n\
         Next step   {next_step}",
        remote.iroh_prefix, redeemed.id
    );
    if let Some(notice) = redeemed
        .notice
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        summary.push_str(&format!("\nNote        {notice}"));
    }
    summary
}

pub(crate) fn run(args: &[OsString]) -> Result<u8, RelayError> {
    let Some(opts) = parse_args(args)? else {
        println!("{USAGE}");
        return Ok(0);
    };
    if opts.dry_run {
        println!("{}", format_dry_run(&opts)?);
        return Ok(0);
    }
    let remote = run_remote_ssh(&opts)?;
    let redeemed = redeem_locally(&remote.invitation_url, &opts)?;
    println!("{}", format_summary(&opts, &remote, &redeemed));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn rejects_ssh_option_injection_and_invalid_targets() {
        for malicious in [
            "-oProxyCommand=sh -c evil",
            "-oProxyCommand=evil",
            "-Jattacker@evil",
            "-p2222",
            "--",
            "-",
            "--option",
            "",
            "user@host with spaces",
            "user@host\ninjected",
            "user@host\0nul",
            "@host",
            "user@",
            "@",
        ] {
            assert!(
                validate_target(malicious).is_err(),
                "validate_target must reject {malicious:?}"
            );
            assert!(
                parse_args_with_env(&os(&[malicious]), None, None).is_err(),
                "parse_args must reject {malicious:?}"
            );
        }

        for valid in [
            "ubuntu@example.com",
            "dev-box",
            "deploy@192.0.2.10",
            "root@[2001:db8::1]",
            "my.user_1@sub-2.host.internal",
        ] {
            assert_eq!(validate_target(valid).unwrap(), valid);
        }
    }

    #[test]
    fn posix_quote_prevents_shell_expansion_in_real_posix_sh() {
        assert!(posix_quote("bad\0nul").is_err());

        let payloads = [
            "simple",
            "Oscar's Build Host",
            "'; touch /tmp/ox-should-never-exist; echo '",
            "$(echo INJECTED)",
            "`echo INJECTED`",
            "$HOME ${PATH} \"double\" \\backslash !history * ? [a-z]",
            "'''multiple'''quotes'''",
        ];
        for payload in payloads {
            let quoted = posix_quote(payload).unwrap();
            let output = Command::new("sh")
                .arg("-c")
                .arg(format!("printf '%s' {quoted}"))
                .output()
                .expect("run /bin/sh");
            assert!(output.status.success());
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                payload,
                "POSIX round-trip mismatch for {payload:?}"
            );
        }
    }

    #[test]
    fn parses_all_supported_flags_and_builds_safe_ssh_invocation() {
        let opts = parse_args_with_env(
            &os(&[
                "oscar@build.example",
                "-p",
                "2222",
                "--name",
                "Oscar's GPU Box $(uname)",
                "--worker-host",
                "--commands",
                "--terminal",
                "--dev",
                "--install-url",
                "https://mirror.example.com/ox/install.sh",
            ]),
            Some("https://mirror.example.com/ox/releases"),
            Some("1"),
        )
        .unwrap()
        .unwrap();

        assert_eq!(opts.target, "oscar@build.example");
        assert_eq!(opts.port, Some(2222));
        assert_eq!(opts.name.as_deref(), Some("Oscar's GPU Box $(uname)"));
        assert!(opts.worker_host && opts.commands && opts.terminal);
        assert_eq!(opts.channel, Some(Channel::Dev));
        assert!(opts.allow_unsigned);
        assert_eq!(
            opts.install_base_url.as_deref(),
            Some("https://mirror.example.com/ox/releases")
        );

        let ssh_argv = build_ssh_args(&opts).unwrap();
        assert_eq!(&ssh_argv[..4], &["-p", "2222", "--", "oscar@build.example"]);
        assert!(ssh_argv[4].starts_with("sh -c '"));

        // Conflicting and invalid options fail cleanly.
        assert!(parse_args_with_env(&os(&["host", "--dev", "--stable"]), None, None).is_err());
        assert!(parse_args_with_env(&os(&["host", "--port", "0"]), None, None).is_err());
        assert!(parse_args_with_env(&os(&["host", "--port", "70000"]), None, None).is_err());
        assert!(
            parse_args_with_env(&os(&["host", "--install-url", "ftp://bad"]), None, None).is_err()
        );
        assert!(parse_args_with_env(&os(&["host", "--name", "   "]), None, None).is_err());
        assert!(parse_args_with_env(&os(&["host", "--name", "bad\nline"]), None, None).is_err());
        assert!(
            parse_args_with_env(&os(&["--help"]), None, None)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn dry_run_describes_exact_steps_without_connecting() {
        let opts = parse_args_with_env(
            &os(&[
                "builder@10.0.0.5",
                "--port=2200",
                "--worker-host",
                "--commands",
                "--no-install",
                "--dry-run",
            ]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        let plan = format_dry_run(&opts).unwrap();
        assert!(
            plan.contains("Dry run: ox host ssh builder@10.0.0.5"),
            "{plan}"
        );
        assert!(plan.contains("ssh -p 2200 -- builder@10.0.0.5"), "{plan}");
        assert!(plan.contains("--no-install"), "{plan}");
        assert!(
            plan.contains("ox host pair --worker-host --commands"),
            "{plan}"
        );
        assert!(plan.contains("ox-host redeem --stdin --json"), "{plan}");
    }

    #[test]
    fn parses_ox_and_iroh_invitations_and_redacts_secrets_on_errors() {
        let key = "5f0b2a6c7d8e9f001122334455667788990011223344556677889900aabbccdd";
        let human = format!(
            "OX_REMOTE_NAME=Studio Mac\n\
             ██▀▀██\n\n\
             Invitation  ox://{key}/#pair=super-secret-token\n\
             Address     ox://{key}\n\
             Code        1A2B-3C4D-5E6F\n"
        );
        let parsed = parse_remote_output(&human).unwrap();
        assert_eq!(parsed.remote_name.as_deref(), Some("Studio Mac"));
        assert_eq!(
            parsed.invitation_url,
            format!("ox://{key}/#pair=super-secret-token")
        );
        assert_eq!(parsed.canonical_iroh_origin, format!("iroh://{key}"));
        assert_eq!(parsed.iroh_prefix, "iroh://5f0b2a6c7d8e9f00…");

        let json_out =
            format!(r#"{{"name":"Headless Box","url":"iroh://{key}/#pair=json-token"}}"#);
        let parsed_json = parse_remote_output(&json_out).unwrap();
        assert_eq!(parsed_json.remote_name.as_deref(), Some("Headless Box"));
        assert_eq!(parsed_json.iroh_prefix, "iroh://5f0b2a6c7d8e9f00…");

        let malformed = "broken output https://evil.invalid/#pair=leaked-secret";
        let err = parse_remote_output(malformed).unwrap_err().to_string();
        assert!(
            !err.contains("leaked-secret"),
            "secret leaked in error: {err}"
        );
        assert!(err.contains("[REDACTED]"), "{err}");
    }
}
