//! Remote host bootstrap and auto-pairing over standard `ssh` (`ox host ssh <target>`).
//!
//! Connects once over OpenSSH to verify or install `ox` and `ox-host` via
//! `install.sh --host` (which verifies the downloaded release archive against
//! its published `.sha256` digest and macOS code signature when applicable),
//! issues a one-time `ox host pair` invitation over the encrypted SSH stdout
//! pipe, and redeems that invitation locally over an anonymous stdin pipe to
//! `ox-host` so subsequent traffic uses OX's E2EE Iroh QUIC transport.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use serde::Deserialize;

use crate::provider::RelayError;

pub(crate) const DEFAULT_INSTALL_URL: &str =
    "https://raw.githubusercontent.com/oxstack/ox/main/install.sh";
const MAX_SSH_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_SSH_STDERR_BYTES: usize = 64 * 1024;
const NO_INSTALL_EXIT_CODE: i32 = 42;
pub(crate) const PARTIAL_PAIRING_EXIT_CODE: u8 = 3;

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
    #[serde(default)]
    pub(crate) error: Option<String>,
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
    if raw
        .split('@')
        .any(|part| part.is_empty() || part.starts_with('-'))
    {
        return Err(format!(
            "Invalid SSH target {raw:?}: expected [user@]host and neither user nor host may start with '-'."
        )
        .into());
    }
    let (user_prefix, host_part) = match raw.rsplit_once('@') {
        Some((user, host)) => (Some(user), host),
        None => (None, raw),
    };
    let normalized_host = if host_part.starts_with('[') || host_part.ends_with(']') {
        if !(host_part.starts_with('[') && host_part.ends_with(']') && host_part.len() > 2) {
            return Err(
                format!("Invalid SSH target {raw:?}: unmatched '[' or ']' in host.").into(),
            );
        }
        let inner = &host_part[1..host_part.len() - 1];
        if inner.starts_with('-') {
            return Err(format!("Invalid SSH target {raw:?}: host cannot start with '-'.").into());
        }
        let (addr_part, zone_part) = match inner.split_once('%') {
            Some((a, z)) => (a, Some(z)),
            None => (inner, None),
        };
        if addr_part.parse::<std::net::Ipv6Addr>().is_err()
            || zone_part.is_some_and(|z| {
                z.is_empty()
                    || !z
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            })
        {
            return Err(format!(
                "Invalid SSH target {raw:?}: bracketed host must be a valid numeric IPv6 address."
            )
            .into());
        }
        inner
    } else if host_part.contains(['[', ']']) {
        return Err(format!("Invalid SSH target {raw:?}: unexpected '[' or ']' in host.").into());
    } else {
        host_part
    };
    Ok(match user_prefix {
        Some(user) => format!("{user}@{normalized_host}"),
        None => normalized_host.to_owned(),
    })
}

fn truncate_utf8_bytes(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

pub(crate) fn validate_name(raw: &str) -> Result<String, RelayError> {
    if raw.chars().any(|c| c.is_control()) {
        return Err("Host name cannot contain control characters.".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Provide a non-empty host name after --name.".into());
    }
    if trimmed.len() > 128 {
        return Err("Use a single-line host name of up to 128 bytes.".into());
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
    script.push_str("fi\n");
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

fn is_qr_block_char(c: char) -> bool {
    matches!(c, '\u{2580}'..='\u{259F}')
}

fn scrub_qr_blocks(text: &str) -> String {
    let mut lines_out: Vec<String> = Vec::new();
    let mut prev_was_qr_placeholder = false;

    for line in text.split('\n') {
        let trimmed = line.trim_end_matches('\r');
        let has_qr = trimmed.chars().any(is_qr_block_char);
        if !has_qr {
            prev_was_qr_placeholder = false;
            lines_out.push(trimmed.to_owned());
            continue;
        }
        if trimmed
            .chars()
            .all(|c| is_qr_block_char(c) || c.is_whitespace())
        {
            if !prev_was_qr_placeholder {
                lines_out.push("[REDACTED QR]".to_owned());
                prev_was_qr_placeholder = true;
            }
            continue;
        }
        prev_was_qr_placeholder = false;
        let mut scrubbed = String::with_capacity(trimmed.len());
        let chars: Vec<char> = trimmed.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if is_qr_block_char(chars[i]) {
                scrubbed.push_str("[REDACTED QR]");
                i += 1;
                while i < chars.len() {
                    if is_qr_block_char(chars[i])
                        || (chars[i] == ' '
                            && i + 1 < chars.len()
                            && is_qr_block_char(chars[i + 1]))
                    {
                        i += 1;
                    } else {
                        break;
                    }
                }
            } else {
                scrubbed.push(chars[i]);
                i += 1;
            }
        }
        lines_out.push(scrubbed);
    }
    lines_out.join("\n")
}

fn scrub_pair_fragments(text: &str) -> String {
    let mut current = text.to_owned();
    for marker in ["#pair=", "%23pair=", "%23pair%3d"] {
        let mut out = String::with_capacity(current.len());
        let mut rest = current.as_str();
        while let Some(idx) = rest.to_ascii_lowercase().find(marker) {
            out.push_str(&rest[..idx]);
            out.push_str("#pair=[REDACTED]");
            let after = &rest[idx + marker.len()..];
            let end = after
                .find(|c: char| {
                    c.is_whitespace()
                        || matches!(c, '"' | '\'' | ')' | ']' | '>' | ',' | '}' | '\\')
                })
                .unwrap_or(after.len());
            rest = &after[end..];
        }
        out.push_str(rest);
        current = out;
    }
    current
}

fn scrub_json_secret_fields(text: &str) -> String {
    const SECRET_KEYS: [&str; 4] = ["short_code", "invitation", "token", "pair_code"];
    let mut current = text.to_owned();
    for key in SECRET_KEYS {
        for needle in [format!("\"{key}\""), format!("\\\"{key}\\\"")] {
            let mut out = String::with_capacity(current.len());
            let mut rest = current.as_str();
            while let Some(idx) = rest.to_ascii_lowercase().find(&needle) {
                let after_key = idx + needle.len();
                out.push_str(&rest[..after_key]);
                let tail = &rest[after_key..];
                let ws1 = tail.len() - tail.trim_start().len();
                if tail[ws1..].starts_with(':') {
                    let after_colon = &tail[ws1 + 1..];
                    let ws2 = after_colon.len() - after_colon.trim_start().len();
                    let val_start = &after_colon[ws2..];
                    if let Some(quote) = val_start.chars().next().filter(|&c| c == '"' || c == '\'')
                    {
                        let inside = &val_start[quote.len_utf8()..];
                        out.push_str(&tail[..ws1 + 1 + ws2]);
                        out.push_str("\"[REDACTED]\"");
                        let mut escaped = false;
                        let mut end_idx = inside.len();
                        for (pos, ch) in inside.char_indices() {
                            if escaped {
                                escaped = false;
                                continue;
                            }
                            if ch == '\\' {
                                escaped = true;
                            } else if ch == quote {
                                end_idx = pos + quote.len_utf8();
                                break;
                            }
                        }
                        rest = &inside[end_idx..];
                        continue;
                    } else if !val_start.is_empty()
                        && !val_start.starts_with(['{', '[', ',', '}', ']'])
                    {
                        let scalar_end = val_start
                            .find(|c: char| c.is_whitespace() || matches!(c, ',' | '}' | ']'))
                            .unwrap_or(val_start.len());
                        let scalar = &val_start[..scalar_end];
                        if !scalar.is_empty() && !scalar.eq_ignore_ascii_case("null") {
                            out.push_str(&tail[..ws1 + 1 + ws2]);
                            out.push_str("\"[REDACTED]\"");
                            rest = &val_start[scalar_end..];
                            continue;
                        }
                    }
                }
                rest = tail;
            }
            out.push_str(rest);
            current = out;
        }
    }
    current
}

fn is_short_code_4_4_4(slice: &[u8]) -> bool {
    if slice.len() != 14 || slice[4] != b'-' || slice[9] != b'-' {
        return false;
    }
    for (idx, &b) in slice.iter().enumerate() {
        if idx == 4 || idx == 9 {
            continue;
        }
        if !b.is_ascii_alphanumeric() {
            return false;
        }
    }
    true
}

fn scrub_short_codes_and_labels(text: &str) -> String {
    let mut lines_out = Vec::new();
    for line in text.split('\n') {
        let trimmed_start = line.trim_start();
        let lower = trimmed_start.to_ascii_lowercase();
        if let Some(after_code) = lower.strip_prefix("code") {
            let orig_after = &trimmed_start["code".len()..];
            let is_code_label = after_code.starts_with(':')
                || after_code.starts_with('\t')
                || after_code.starts_with("  ")
                || after_code.strip_prefix(' ').is_some_and(|s| {
                    let tok = s.trim();
                    (tok.len() == 12 && tok.bytes().all(|b| b.is_ascii_alphanumeric()))
                        || (tok.len() == 14 && is_short_code_4_4_4(tok.as_bytes()))
                });
            if is_code_label && !orig_after.trim().is_empty() {
                let indent = &line[..line.len() - trimmed_start.len()];
                lines_out.push(format!("{indent}Code [REDACTED]"));
                continue;
            }
        }

        // Scrub standalone `XXXX-XXXX-XXXX` manual short codes without touching
        // UUIDs (`8-4-4-4-12`), dates (`4-2-2`), or target triples.
        let bytes = line.as_bytes();
        let mut scrubbed = String::with_capacity(line.len());
        let mut cursor = 0;
        let mut idx = 0;
        while idx + 14 <= bytes.len() {
            let prev_ok = idx == 0 || {
                let prev = bytes[idx - 1];
                !prev.is_ascii_alphanumeric() && prev != b'-'
            };
            let next_ok = idx + 14 == bytes.len() || {
                let next = bytes[idx + 14];
                !next.is_ascii_alphanumeric() && next != b'-'
            };
            if prev_ok
                && next_ok
                && line.is_char_boundary(idx)
                && line.is_char_boundary(idx + 14)
                && is_short_code_4_4_4(&bytes[idx..idx + 14])
            {
                scrubbed.push_str(&line[cursor..idx]);
                scrubbed.push_str("[REDACTED]");
                idx += 14;
                cursor = idx;
            } else {
                idx += 1;
            }
        }
        scrubbed.push_str(&line[cursor..]);
        lines_out.push(scrubbed);
    }
    lines_out.join("\n")
}

pub(crate) fn redact_pairing_secrets(text: &str) -> String {
    let step1 = scrub_qr_blocks(text);
    let step2 = scrub_pair_fragments(&step1);
    let step3 = scrub_json_secret_fields(&step2);
    scrub_short_codes_and_labels(&step3)
}

fn trim_incomplete_utf8_tail(bytes: &[u8]) -> &[u8] {
    let check_from = bytes.len().saturating_sub(3);
    for idx in (check_from..bytes.len()).rev() {
        let b = bytes[idx];
        if (b & 0b1000_0000) == 0 {
            break;
        }
        if (b & 0b1100_0000) == 0b1100_0000 {
            let width = if b < 0b1110_0000 {
                2
            } else if b < 0b1111_0000 {
                3
            } else if b < 0b1111_1000 {
                4
            } else {
                1
            };
            if bytes.len() - idx < width {
                return &bytes[..idx];
            }
            break;
        }
    }
    bytes
}

/// Cap a raw diagnostic stream (`stderr` or malformed `stdout`) at `max_bytes`
/// without splitting a trailing line or token where a partial manual pairing
/// code (e.g. `ABCD-EFGH-JK` cut from `ABCD-EFGH-JKLM`) could evade the
/// `XXXX-XXXX-XXXX` scrubber, then redact secrets and append `[truncated]`.
pub(crate) fn redact_and_cap_output(raw: &[u8], max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return redact_pairing_secrets(String::from_utf8_lossy(raw).trim());
    }
    let safe_bytes = trim_incomplete_utf8_tail(&raw[..max_bytes]);
    let lossy = String::from_utf8_lossy(safe_bytes);
    let tail_window_start = {
        let mut idx = lossy.len().saturating_sub(4096);
        while idx < lossy.len() && !lossy.is_char_boundary(idx) {
            idx += 1;
        }
        idx
    };
    let tail_window = &lossy[tail_window_start..];
    let trimmed_boundary = if let Some(rel_nl) = tail_window.rfind('\n') {
        &lossy[..tail_window_start + rel_nl]
    } else if let Some(rel_ws) = tail_window.rfind(char::is_whitespace) {
        &lossy[..tail_window_start + rel_ws]
    } else {
        lossy.trim_end_matches(|c: char| {
            c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '=' | '#' | '%' | '"' | '\'')
        })
    };
    let redacted = redact_pairing_secrets(trimmed_boundary.trim());
    if redacted.is_empty() {
        "[truncated]".to_owned()
    } else {
        format!("{redacted}\n[truncated]")
    }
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
                .collect();
            let cleaned = truncate_utf8_bytes(&cleaned, 128);
            if !cleaned.is_empty() {
                remote_name = Some(cleaned.to_owned());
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
                let cleaned: String = n.chars().filter(|c| !c.is_control()).collect();
                let cleaned = truncate_utf8_bytes(&cleaned, 128);
                if !cleaned.is_empty() {
                    remote_name = Some(cleaned.to_owned());
                }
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
        let preview = redact_and_cap_output(stdout.as_bytes(), MAX_SSH_STDERR_BYTES);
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
        .stderr(Stdio::piped())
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
    let mut stderr_pipe = child.stderr.take().expect("piped ssh stderr");

    let (raw_stdout, overflowed, raw_stderr, status) =
        std::thread::scope(|scope| -> io::Result<_> {
            let stderr_reader = scope.spawn(move || {
                let mut captured = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
                    match stderr_pipe.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            let remaining =
                                (MAX_SSH_STDERR_BYTES + 1).saturating_sub(captured.len());
                            if remaining > 0 {
                                captured.extend_from_slice(&chunk[..n.min(remaining)]);
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                captured
            });

            let mut captured_out = Vec::new();
            let mut overflow = false;
            let mut chunk = [0u8; 8192];
            loop {
                match stdout_pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        let keep = (MAX_SSH_OUTPUT_BYTES + 1).saturating_sub(captured_out.len());
                        captured_out.extend_from_slice(&chunk[..n.min(keep)]);
                        if captured_out.len() > MAX_SSH_OUTPUT_BYTES {
                            overflow = true;
                            break;
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => {
                        drop(stdout_pipe);
                        let _ = child.kill();
                        let _ = stderr_reader.join();
                        let _ = child.wait();
                        return Err(err);
                    }
                }
            }
            // Always close our stdout read end before waiting so a chatty child
            // never blocks in the kernel on a full pipe buffer.
            drop(stdout_pipe);
            if overflow {
                let _ = child.kill();
            }
            let captured_err = stderr_reader.join().unwrap_or_default();
            let status = child.wait()?;
            Ok((captured_out, overflow, captured_err, status))
        })?;

    if overflowed {
        return Err("Remote SSH bootstrap output exceeded 256 KiB.".into());
    }
    let redacted_stderr = redact_and_cap_output(&raw_stderr, MAX_SSH_STDERR_BYTES);
    if !status.success() {
        if opts.no_install && status.code() == Some(NO_INSTALL_EXIT_CODE) {
            return Err(format!(
                "`ox` and `ox-host` are not installed on {} (--no-install was specified).\n  fix: ox host ssh {}",
                opts.target, opts.target
            )
            .into());
        }
        if redacted_stderr.is_empty() {
            return Err(
                format!("Remote SSH bootstrap on {} failed ({status}).", opts.target).into(),
            );
        }
        return Err(format!(
            "Remote SSH bootstrap on {} failed ({status}): {redacted_stderr}",
            opts.target
        )
        .into());
    }
    let text = String::from_utf8_lossy(&raw_stdout);
    parse_remote_output(&text).map_err(|err| {
        if text.trim().is_empty() && !redacted_stderr.is_empty() {
            format!("{err} (remote stderr: {redacted_stderr})").into()
        } else {
            err
        }
    })
}

fn redeem_locally(
    ox_host: &Path,
    invitation_url: &str,
    opts: &SshOptions,
) -> Result<RedeemedHost, RelayError> {
    let mut cmd = Command::new(ox_host);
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
    let parsed_receipt = if output.status.success() || !output.stdout.trim_ascii().is_empty() {
        serde_json::from_slice::<RedeemedHost>(&output.stdout).ok()
    } else {
        None
    };
    let mut receipt = match parsed_receipt {
        Some(receipt) => receipt,
        None if !output.status.success() => {
            let stderr = redact_and_cap_output(&output.stderr, MAX_SSH_STDERR_BYTES);
            let msg = if stderr.is_empty() {
                format!("Local pairing redemption failed ({}).", output.status)
            } else {
                format!("Local pairing redemption failed: {stderr}")
            };
            return Err(msg.into());
        }
        None => {
            let err = serde_json::from_slice::<RedeemedHost>(&output.stdout)
                .expect_err("already failed above");
            return Err(format!(
                "Could not parse local pairing confirmation from {}: {err}",
                ox_host.display()
            )
            .into());
        }
    };
    receipt.error = receipt
        .error
        .as_deref()
        .map(redact_pairing_secrets)
        .filter(|s| !s.trim().is_empty());
    receipt.notice = receipt
        .notice
        .as_deref()
        .map(redact_pairing_secrets)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| receipt.error.clone());
    Ok(receipt)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PartialPairingError {
    pub(crate) summary: String,
    pub(crate) message: String,
    pub(crate) established_roles: Vec<&'static str>,
    pub(crate) missing_roles: Vec<&'static str>,
}

#[derive(Debug)]
pub(crate) enum RedemptionError {
    Partial(PartialPairingError),
    Total(RelayError),
}

fn confirmed_roles(redeemed: &RedeemedHost) -> Vec<&'static str> {
    let mut roles = Vec::new();
    if redeemed.device_paired {
        roles.push("device pairing");
    }
    if redeemed.host_linked {
        roles.push("session-host link");
    }
    roles
}

fn effective_invitation_grants(opts: &SshOptions, redeemed: &RedeemedHost) -> Vec<&'static str> {
    let mut grants = Vec::new();
    if redeemed.device_paired {
        grants.push("device");
        if opts.terminal {
            grants.push("terminal");
        }
    }
    if redeemed.host_linked {
        if opts.worker_host {
            grants.push("worker-host");
        }
        if opts.commands {
            grants.push("commands");
        }
        if !opts.worker_host && !opts.commands {
            grants.push("host-link");
        }
    }
    grants
}

fn unestablished_grants(opts: &SshOptions, redeemed: &RedeemedHost) -> Vec<&'static str> {
    let mut missing = Vec::new();
    if !redeemed.device_paired {
        missing.push("device");
        if opts.terminal {
            missing.push("terminal");
        }
    }
    if (opts.worker_host || opts.commands) && !redeemed.host_linked {
        if opts.worker_host {
            missing.push("worker-host");
        }
        if opts.commands {
            missing.push("commands");
        }
    }
    missing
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
    let want_link = opts.worker_host || opts.commands;
    let heading = match (redeemed.device_paired, redeemed.host_linked) {
        (true, true) => format!("Paired and linked remote host {host_name}"),
        (true, false) if want_link => {
            format!("Partially paired remote host {host_name} (session-host link not established)")
        }
        (true, false) => format!("Paired remote host {host_name}"),
        (false, true) => {
            format!("Partially linked remote host {host_name} (device pairing not established)")
        }
        (false, false) => {
            format!("Remote host {host_name} (no local pairing or link roles established)")
        }
    };
    let confirmed = confirmed_roles(redeemed);
    let confirmed_line = if confirmed.is_empty() {
        "none".to_owned()
    } else {
        confirmed.join(", ")
    };
    let effective = effective_invitation_grants(opts, redeemed);
    let requested = enabled_grants(opts);
    let missing_grants = unestablished_grants(opts, redeemed);
    let grants_line = if effective.is_empty() {
        format!("none (requested in invitation: {})", requested.join(", "))
    } else if missing_grants.is_empty() {
        format!("{} (requested in invitation)", effective.join(", "))
    } else {
        format!(
            "{} (requested in invitation; not established: {})",
            effective.join(", "),
            missing_grants.join(", ")
        )
    };
    let next_step = if redeemed.host_linked && opts.worker_host {
        "ox worker hosts"
    } else if redeemed.host_linked {
        "ox host devices"
    } else if redeemed.device_paired {
        "ox desktop ."
    } else {
        "ox host status"
    };
    let mut summary = format!(
        "{heading}\n\
         Address     {} ({})\n\
         Confirmed   {confirmed_line}\n\
         Grants      {grants_line}\n\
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
        let clean_notice = redact_pairing_secrets(notice);
        summary.push_str(&format!("\nNote        {clean_notice}"));
    }
    summary
}

pub(crate) fn evaluate_redemption(
    opts: &SshOptions,
    remote: &RemoteBootstrapOutput,
    redeemed: &RedeemedHost,
) -> Result<String, RedemptionError> {
    let want_device = true;
    let want_link = opts.worker_host || opts.commands;
    let mut missing_roles = Vec::new();
    if want_device && !redeemed.device_paired {
        missing_roles.push("device pairing");
    }
    if want_link && !redeemed.host_linked {
        missing_roles.push("session-host link");
    }
    let established_roles = confirmed_roles(redeemed);
    let summary = format_summary(opts, remote, redeemed);

    if missing_roles.is_empty() {
        return Ok(summary);
    }

    let notice_suffix = redeemed
        .notice
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|n| format!(" ({})", redact_pairing_secrets(n)))
        .unwrap_or_default();

    if established_roles.is_empty() {
        return Err(RedemptionError::Total(
            format!(
                "Local pairing redemption on {} established neither device pairing nor a session-host link{notice_suffix}.",
                opts.target
            )
            .into(),
        ));
    }

    let missing_grants = unestablished_grants(opts, redeemed);
    let message = format!(
        "Partial pairing failure on {}: established {}, but failed to establish {} (unestablished grants: {}){notice_suffix}.",
        opts.target,
        established_roles.join(", "),
        missing_roles.join(", "),
        missing_grants.join(", ")
    );
    Err(RedemptionError::Partial(PartialPairingError {
        summary,
        message,
        established_roles,
        missing_roles,
    }))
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
    let ox_host = crate::desktop_launch::companion("ox-host")?;
    let remote = run_remote_ssh(&opts)?;
    let redeemed = redeem_locally(&ox_host, &remote.invitation_url, &opts)?;
    match evaluate_redemption(&opts, &remote, &redeemed) {
        Ok(summary) => {
            println!("{summary}");
            Ok(0)
        }
        Err(RedemptionError::Partial(partial)) => {
            println!("{}", partial.summary);
            eprintln!(
                "{}",
                crate::ui::render_error("ox", &partial.message, crate::ui::stderr_color())
            );
            Ok(PARTIAL_PAIRING_EXIT_CODE)
        }
        Err(RedemptionError::Total(err)) => Err(err),
    }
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
            "user@-host",
            "user@-oProxyCommand=evil",
            "user@@host",
            "root@[::1",
            "root@::1]",
            "root@[-evil]",
            "root@[not-an-ipv6]",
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

        for (valid, expected) in [
            ("ubuntu@example.com", "ubuntu@example.com"),
            ("dev-box", "dev-box"),
            ("deploy@192.0.2.10", "deploy@192.0.2.10"),
            ("[::1]", "::1"),
            ("root@[2001:db8::1]", "root@2001:db8::1"),
            ("deploy@[fe80::1%eth0]", "deploy@fe80::1%eth0"),
            (
                "my.user_1@sub-2.host.internal",
                "my.user_1@sub-2.host.internal",
            ),
        ] {
            assert_eq!(validate_target(valid).unwrap(), expected);
        }
    }

    #[test]
    fn posix_quote_prevents_shell_expansion_in_real_posix_sh() {
        assert!(posix_quote("bad\0nul").is_err());
        let tmp = tempfile::tempdir().unwrap();
        let probe = tmp.path().join("should-never-exist");
        let injection = format!("'; touch {}; echo '", probe.display());

        let payloads = [
            "simple",
            "Oscar's Build Host",
            injection.as_str(),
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
        assert!(!probe.exists());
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

        let malformed = concat!(
            "broken output https://evil.invalid/#pair=leaked-secret\n",
            "██▀▀▄▄░░▒▒▓▓\n",
            "▀▀██▄▄░░▒▒▓▓\n",
            "Code        9A8B-7C6D-5E4F\n",
            "inline manual code ZZZZ-YYYY-1234 and uuid 0123abcd-0123-4abc-8def-0123456789ab\n",
            r#"{"short_code":"JSON-SECRET-99","invitation":"raw-inv-secret","token":"tok-secret-42"}"#,
        );
        let err = parse_remote_output(malformed).unwrap_err().to_string();
        for secret in [
            "leaked-secret",
            "9A8B-7C6D-5E4F",
            "ZZZZ-YYYY-1234",
            "JSON-SECRET-99",
            "raw-inv-secret",
            "tok-secret-42",
        ] {
            assert!(
                !err.contains(secret),
                "secret {secret:?} leaked in error: {err}"
            );
        }
        assert!(
            !err.chars().any(is_qr_block_char),
            "QR Unicode blocks leaked in error: {err}"
        );
        assert!(
            err.contains("0123abcd-0123-4abc-8def-0123456789ab"),
            "non-secret UUID should remain intact: {err}"
        );
        assert!(err.contains("[REDACTED]"), "{err}");
        assert!(err.contains("[REDACTED QR]"), "{err}");

        // 128-byte limit enforced by byte length (matching HostProfile), not char count.
        let multibyte_over_128_bytes = "é".repeat(65); // 65 chars = 130 UTF-8 bytes
        assert!(validate_name(&multibyte_over_128_bytes).is_err());
        let multibyte_128_bytes = "é".repeat(64); // 64 chars = 128 UTF-8 bytes
        assert_eq!(
            validate_name(&multibyte_128_bytes).unwrap(),
            multibyte_128_bytes
        );

        // Partial pairing (`device_paired: false, host_linked: true`) produces a Partial error
        // and never claims device or terminal grants were established.
        let opts = parse_args_with_env(
            &os(&["ubuntu@gpu.example", "--terminal", "--worker-host"]),
            None,
            None,
        )
        .unwrap()
        .unwrap();
        let partial_receipt = RedeemedHost {
            id: "0123abcd-0123-4abc-8def-0123456789ab".into(),
            name: "GPU Box".into(),
            origin: format!("iroh://{key}"),
            device_paired: false,
            host_linked: true,
            notice: Some("Linked session host (desktop pairing skipped: locked)".into()),
            error: None,
        };
        let Err(RedemptionError::Partial(partial)) =
            evaluate_redemption(&opts, &parsed, &partial_receipt)
        else {
            panic!("expected partial pairing failure");
        };
        assert_eq!(partial.established_roles, vec!["session-host link"]);
        assert_eq!(partial.missing_roles, vec!["device pairing"]);
        assert!(partial.summary.contains("Confirmed   session-host link"));
        assert!(
            partial.summary.contains(
                "worker-host (requested in invitation; not established: device, terminal)"
            ),
            "{}",
            partial.summary
        );
        assert!(partial.message.contains("Partial pairing failure"));

        // Symmetric partial pairing (`device_paired: true, host_linked: false` when
        // `--worker-host` or `--commands` was requested) also produces a Partial error.
        let reverse_partial_receipt = RedeemedHost {
            id: "0123abcd-0123-4abc-8def-0123456789ab".into(),
            name: "GPU Box".into(),
            origin: format!("iroh://{key}"),
            device_paired: true,
            host_linked: false,
            notice: Some("Desktop paired, but host link failed: local host offline".into()),
            error: Some("Desktop paired, but host link failed: local host offline".into()),
        };
        let Err(RedemptionError::Partial(rev_partial)) =
            evaluate_redemption(&opts, &parsed, &reverse_partial_receipt)
        else {
            panic!("expected symmetric partial pairing failure");
        };
        assert_eq!(rev_partial.established_roles, vec!["device pairing"]);
        assert_eq!(rev_partial.missing_roles, vec!["session-host link"]);
        assert!(
            rev_partial.summary.starts_with(
                "Partially paired remote host Studio Mac (session-host link not established)"
            ),
            "{}",
            rev_partial.summary
        );
        assert!(rev_partial.summary.contains("Confirmed   device pairing"));
        assert!(
            rev_partial.summary.contains(
                "device, terminal (requested in invitation; not established: worker-host)"
            ),
            "{}",
            rev_partial.summary
        );
        assert!(rev_partial.message.contains("Partial pairing failure"));
    }

    #[test]
    fn redacts_numeric_unquoted_json_secrets_and_64kib_boundary_straddling_codes() {
        // 1. Numeric and unquoted JSON secret values for all secret keys.
        let unquoted_json = concat!(
            r#"{"pair_code":123456789012,"short_code":987654321098,"#,
            r#""token":unquoted_secret_tok_77,"invitation":bare_inv_888,"keep":42,"pair_code":null}"#,
        );
        let scrubbed_json = redact_pairing_secrets(unquoted_json);
        for secret in [
            "123456789012",
            "987654321098",
            "unquoted_secret_tok_77",
            "bare_inv_888",
        ] {
            assert!(
                !scrubbed_json.contains(secret),
                "unquoted JSON secret {secret:?} leaked: {scrubbed_json}"
            );
        }
        assert!(
            scrubbed_json.contains(r#""keep":42"#),
            "non-secret numeric field should remain intact: {scrubbed_json}"
        );
        assert!(
            scrubbed_json.contains(r#""pair_code":null"#),
            "null JSON value should remain intact: {scrubbed_json}"
        );

        // 2. Manual pairing code straddling the exact 64 KiB (MAX_SSH_STDERR_BYTES) boundary:
        //    - multi-line stream where the final line is split mid-code (`ABCD-EFGH-JK`)
        //    - single-line space-delimited stream where the final word is split mid-code
        //    - single-line delimiter-only stream without any newline or space
        let boundary_code = "ABCD-EFGH-JKLM";
        for sep in ["\n", " ", ":"] {
            let prefix_len = MAX_SSH_STDERR_BYTES - sep.len() - "ABCD-EFGH-JK".len();
            let mut raw = "x".repeat(prefix_len);
            raw.push_str(sep);
            raw.push_str(boundary_code);
            assert!(raw.len() > MAX_SSH_STDERR_BYTES);
            // Confirm naive 64 KiB slicing would have left `ABCD-EFGH-JK` right at the cut!
            assert!(
                raw[..MAX_SSH_STDERR_BYTES].ends_with("ABCD-EFGH-JK"),
                "test setup must straddle the 64 KiB boundary"
            );

            let capped = redact_and_cap_output(raw.as_bytes(), MAX_SSH_STDERR_BYTES);
            assert!(
                !capped.contains("ABCD"),
                "split manual code fragment leaked across 64 KiB boundary (sep={sep:?}): {capped}"
            );
            assert!(
                !capped.contains("EFGH"),
                "split manual code fragment leaked across 64 KiB boundary (sep={sep:?}): {capped}"
            );
            assert!(
                capped.ends_with("[truncated]"),
                "truncated output must end with [truncated]: {capped}"
            );
        }
    }
}
