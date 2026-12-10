//! `ox host doctor`: one screen on the session host's health.
//!
//! Each check prints `ok`, `warn` or `FAIL` with the fix. Any FAIL is a
//! blocking problem and makes the command exit non-zero: the host is stopped,
//! remote access is on but the host key listener is not running, or a stock
//! client is below OX's floor.
use crate::{control, durable::Ledger, handover, runtime::RuntimeConfig};
use ox_host_service::{Paths, errlog};
use std::{
    io,
    path::PathBuf,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

const GATE: &str = include_str!("../../gate.toml");
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Level {
    Ok,
    Warn,
    Fail,
}

#[derive(Default)]
pub(crate) struct Report {
    lines: Vec<(Level, String)>,
}
impl Report {
    fn add(&mut self, level: Level, text: impl Into<String>) {
        self.lines.push((level, text.into()));
    }
    fn info(&mut self, text: impl Into<String>) {
        self.add(Level::Ok, text);
    }
    pub(crate) fn failures(&self) -> usize {
        self.lines.iter().filter(|(l, _)| *l == Level::Fail).count()
    }
    fn print(&self) {
        for (level, text) in &self.lines {
            let tag = match level {
                Level::Ok => "  ok  ",
                Level::Warn => "  warn",
                Level::Fail => "  FAIL",
            };
            println!("{tag} {text}");
        }
    }
}

pub(crate) fn run(paths: &Paths, args: &[String]) -> io::Result<()> {
    let errors = match args {
        [] => 10,
        [flag] if matches!(flag.as_str(), "-h" | "--help") => {
            println!("Usage: ox host doctor [--errors N]");
            return Ok(());
        }
        [flag, n] if flag == "--errors" => n
            .parse()
            .map_err(|_| io::Error::other("--errors takes a number"))?,
        _ => return Err(io::Error::other("Usage: ox host doctor [--errors N]")),
    };
    let mut report = Report::default();
    let running = host(paths, &mut report);
    if running {
        remote(paths, &mut report);
    } else {
        report.add(
            Level::Warn,
            "remote access: not checked while the host is stopped",
        );
    }
    stock_clients(&mut report, &search_path());
    routes(paths, &mut report);
    recent_errors(paths, &mut report, errors);
    report.print();
    match report.failures() {
        0 => {
            println!("\nOX host is healthy.");
            Ok(())
        }
        n => Err(io::Error::other(format!("{n} blocking problem(s)"))),
    }
}

fn host(paths: &Paths, report: &mut Report) -> bool {
    report.info(format!("socket: {}", paths.socket.display()));
    report.info(format!("state: {}", paths.state_dir.display()));
    match ox_host_service::service_installed() {
        Ok(true) => report.info("login service: installed"),
        Ok(false) => report.add(
            Level::Warn,
            "login service: not installed; the desktop starts the host on demand. Run `ox host install` to keep it running after login.",
        ),
        Err(e) => report.add(Level::Warn, format!("login service: {e}")),
    }
    if let Some(last) = handover::peek(&paths.state_dir) {
        report.info(format!(
            "last stop: {} of {} ({} running turn(s) interrupted)",
            last.reason, last.version, last.running
        ));
    }
    match control::probe(paths) {
        Ok(None) => {
            report.add(
                Level::Fail,
                "host: stopped. Start it with `ox desktop .` or `ox host install`.",
            );
            false
        }
        Err(e) => {
            report.add(
                Level::Fail,
                format!("host: not answering ({e}). Run `ox host restart`."),
            );
            false
        }
        Ok(Some(probe)) if probe.refused.is_some() => {
            report.add(
                Level::Fail,
                format!(
                    "host: running (pid {}) but refused this version: {}",
                    probe.pid,
                    probe.refused.as_deref().unwrap_or_default()
                ),
            );
            true
        }
        Ok(Some(probe)) => {
            match &probe.host {
                Some(info) => {
                    if let Some(id) = &info.id {
                        report.info(format!("host identity: {} ({id})", info.name.as_deref().unwrap_or("unnamed")));
                    }
                    report.info(format!(
                        "host: running, version {}, epoch {}, pid {}, protocol {} ({})",
                        info.version,
                        info.epoch,
                        probe.pid,
                        probe.version,
                        probe.capabilities.join(", ")
                    ));
                    if let Some(policy) = info.mode_policy {
                        report.info(format!("host mode policy: {}", policy.label()));
                    }
                    if !info.labels.is_empty() {
                        report.info(format!("host labels: {}", info.labels.join(", ")));
                    }
                    if let Some(r) = &info.resources {
                        report.info(format!("host resources: {} {}, {:.1} GiB available of {:.1} GiB, load {:.1}, {} active workers",
                            r.os, r.arch, r.available_memory as f64 / 1_073_741_824., r.total_memory as f64 / 1_073_741_824., r.load_one_minute, r.running_workers));
                    }
                    if info.version != handover::version() {
                        report.add(
                            Level::Warn,
                            format!(
                                "host: running {} but {} is installed. Run `ox host restart` to finish running turns and switch.",
                                info.version,
                                handover::version()
                            ),
                        );
                    }
                }
                None => report.add(
                    Level::Warn,
                    format!(
                        "host: running (pid {}) an older build without version reporting. Run `ox host restart`.",
                        probe.pid
                    ),
                ),
            }
            if !ox_desk_core::host_protocol::supported(probe.version) {
                report.add(
                    Level::Fail,
                    ox_desk_core::host_protocol::version_mismatch(
                        probe.version,
                        ox_desk_core::host_protocol::VERSION,
                    ),
                );
            }
            true
        }
    }
}

fn remote(paths: &Paths, report: &mut Report) {
    let status =
        match ox_host_web::admin::request(&paths.state_dir, &ox_host_web::admin::Request::Status) {
            Ok(s) => s,
            Err(e) => {
                report.add(
                    Level::Warn,
                    format!("remote access: no answer from the host ({e})"),
                );
                return;
            }
        };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    for (level, line) in remote_lines(&paths.state_dir, &status, now) {
        report.add(level, line);
    }
}

fn class_name(class: ox_host_web::admin::DeviceClass) -> &'static str {
    match class {
        ox_host_web::admin::DeviceClass::Phone => "phone",
        ox_host_web::admin::DeviceClass::Desktop => "desktop",
        ox_host_web::admin::DeviceClass::Host => "worker host",
    }
}

/// Remote access as the host reports it: whether it answers on its key,
/// where the key is kept, its home relay, and what is paired.
fn remote_lines(
    state_dir: &std::path::Path,
    status: &ox_host_web::admin::Reply,
    now: i64,
) -> Vec<(Level, String)> {
    let mut lines = Vec::new();
    if status.devices.is_empty() {
        lines.push((Level::Ok, "paired devices: none".to_owned()));
    }
    for d in &status.devices {
        lines.push((
            Level::Ok,
            format!(
                "paired device: {} ({}), last contact {}{}",
                d.label,
                class_name(d.class),
                ago(now, d.last_used),
                if d.terminal { ", terminal allowed" } else { "" }
            ),
        ));
    }
    for host in &status.worker_hosts {
        if let Some(grant) = &host.worker {
            lines.push((Level::Ok, format!(
                "worker host: {}, launches {}, ceiling {}, memory sync {}, session moves {}, commands {}, last contact {}",
                host.label,
                if grant.may_launch { "on" } else { "off" },
                grant.ceiling.name(),
                if grant.may_sync_memory { "on" } else { "off" },
                if grant.may_accept_moves { "on" } else { "off" },
                if grant.may_run_commands {
                    "on (unattended; recorded in host-commands.log)"
                } else {
                    "off"
                },
                ago(now, host.last_used)
            )));
        }
    }
    for line in crate::pairing::legacy_lines(&status.legacy_tailscale) {
        lines.push((Level::Warn, line));
    }
    let Some(origin) = status.iroh.as_deref().filter(|_| status.enabled) else {
        lines.push((Level::Ok, "remote access: off".to_owned()));
        return lines;
    };
    lines.push((Level::Ok, format!("remote access: on, {origin}")));
    lines.push((
        Level::Ok,
        format!("host key: {}", state_dir.join("iroh-key.json").display()),
    ));
    match &status.iroh_relay {
        Some(relay) if relay.connected => {
            lines.push((Level::Ok, format!("home relay: {} connected", relay.url)))
        }
        Some(relay) => lines.push((
            Level::Warn,
            format!(
                "home relay: {} not connected ({}). Devices on other networks find and reach this host through it; check this host's internet connection.",
                relay.url,
                relay.error.as_deref().unwrap_or("no connection yet")
            ),
        )),
        None => lines.push((
            Level::Warn,
            "home relay: none. Only devices that can reach this host directly can connect."
                .to_owned(),
        )),
    }
    if let Some(relay) = status.relay.as_ref().filter(|r| r.url.is_some()) {
        let level = if relay.error.is_some() || relay.fallback {
            Level::Warn
        } else {
            Level::Ok
        };
        for line in relay.lines() {
            lines.push((level, line.to_lowercase_first()));
        }
    }
    lines
}

trait LowerFirst {
    fn to_lowercase_first(&self) -> String;
}
impl LowerFirst for String {
    /// Doctor lines start in lower case.
    fn to_lowercase_first(&self) -> String {
        let mut chars = self.chars();
        match chars.next() {
            Some(first) => first.to_lowercase().chain(chars).collect(),
            None => String::new(),
        }
    }
}

fn ago(now: i64, then: i64) -> String {
    if then <= 0 {
        return "never".into();
    }
    match (now - then).max(0) {
        s if s < 120 => "just now".into(),
        s if s < 7200 => format!("{} min ago", s / 60),
        s if s < 172_800 => format!("{} h ago", s / 3600),
        s => format!("{} days ago", s / 86_400),
    }
}

fn search_path() -> Vec<PathBuf> {
    RuntimeConfig::discover()
        .map(|c| std::env::split_paths(&c.path).collect())
        .unwrap_or_default()
}

pub(crate) fn floor(client: &str) -> Option<String> {
    let mut section = "";
    for line in GATE.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name;
        } else if section == client
            && let Some(v) = line.strip_prefix("minimum_version")
        {
            return Some(
                v.trim_start_matches([' ', '='])
                    .trim()
                    .trim_matches('"')
                    .to_owned(),
            );
        }
    }
    None
}

fn parse_version(text: &str) -> Option<Vec<u64>> {
    text.split_whitespace().find_map(|w| {
        let parts: Option<Vec<u64>> = w.split('.').map(|p| p.parse().ok()).collect();
        parts.filter(|p| p.len() >= 2)
    })
}

pub(crate) fn below(version: &str, floor: &str) -> bool {
    match (parse_version(version), parse_version(floor)) {
        (Some(v), Some(f)) => v < f,
        _ => false,
    }
}

/// The update command for the channel that owns this Codex. All of them ship
/// the same native binary; `brew install` would leave an old cask in place.
pub(crate) fn codex_update(bin: &std::path::Path) -> &'static str {
    let real = bin.canonicalize().unwrap_or_else(|_| bin.to_path_buf());
    let has = |name: &str| real.components().any(|c| c.as_os_str() == name);
    if has("mise") {
        "mise use --global codex@latest"
    } else if has("Caskroom") || has("Cellar") {
        "brew upgrade --cask codex"
    } else {
        "npm install -g @openai/codex@latest"
    }
}

fn stock_clients(report: &mut Report, path: &[PathBuf]) {
    let mut found = 0;
    for (client, binary, install) in [
        (
            "codex",
            "codex",
            Some("npm install -g @openai/codex@latest"),
        ),
        ("claude", "claude", Some("claude update")),
        ("antigravity", "agy", None),
        (
            "opencode",
            "opencode",
            Some("npm install -g opencode-ai@latest"),
        ),
    ] {
        let floor = floor(client);
        let Some(bin) = path.iter().map(|p| p.join(binary)).find(|p| p.is_file()) else {
            let message = match &floor {
                Some(floor) => format!("{binary}: not found on PATH (tested baseline {floor})"),
                None => format!("{binary}: not found on PATH"),
            };
            report.add(Level::Warn, message);
            continue;
        };
        found += 1;
        let install = if client == "codex" {
            Some(codex_update(&bin))
        } else {
            install
        };
        let version = Command::new(&bin)
            .arg("--version")
            .env("NO_COLOR", "1")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
        match (version, floor) {
            (None, _) => report.add(
                Level::Fail,
                format!("{binary}: {} does not run", bin.display()),
            ),
            (Some(v), Some(floor)) if below(&v, &floor) => {
                let suffix = install
                    .map(|cmd| format!(" Update: {cmd}"))
                    .unwrap_or_default();
                report.add(
                    Level::Warn,
                    format!("{binary}: {v} is older than OX's tested baseline {floor}.{suffix}"),
                );
            }
            (Some(v), Some(floor)) => report.info(format!("{binary}: {v} (floor {floor})")),
            (Some(v), None) => report.info(format!("{binary}: {v}")),
        }
    }
    if found == 0 {
        report.add(
            Level::Fail,
            "stock clients: none of Codex, Claude Code, Antigravity, or OpenCode is installed",
        );
    }
}

fn routes(paths: &Paths, report: &mut Report) {
    let Ok(ledger) = Ledger::open(&paths.state_dir) else {
        report.add(Level::Warn, "routes: the session ledger could not be read");
        return;
    };
    if ledger.data.scopes.is_empty() {
        report.info("routes in use: none yet");
    }
    for scope in &ledger.data.scopes {
        report.info(format!(
            "route in use: {} in {} ({} session(s))",
            scope.scope.route.label(),
            scope.scope.project.display(),
            scope.sessions.len()
        ));
    }
}

fn recent_errors(paths: &Paths, report: &mut Report, n: usize) {
    let errors = errlog::tail(&paths.state_dir, n);
    if errors.is_empty() {
        report.info("host errors: none recorded");
        return;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    report.info(format!("host errors: last {}", errors.len()));
    for (at, message) in errors {
        report.info(format!("  {}: {message}", ago(now, at as i64)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn codex_updates_through_the_channel_that_installed_it() {
        use std::path::Path;
        let update = |p: &str| codex_update(Path::new(p));
        assert_eq!(
            update("/opt/homebrew/Caskroom/codex/0.170.0/codex"),
            "brew upgrade --cask codex"
        );
        assert_eq!(
            update("/home/a/.local/share/mise/installs/codex/0.170.0/codex"),
            "mise use --global codex@latest"
        );
        assert_eq!(
            update("/usr/lib/node_modules/@openai/codex/bin/codex.js"),
            "npm install -g @openai/codex@latest"
        );
    }

    #[test]
    fn floors_come_from_the_gate_and_versions_compare_numerically() {
        assert!(floor("codex").is_some() && floor("claude").is_some());
        assert!(below("codex-cli 0.99.0", "0.171.0"));
        assert!(!below("codex-cli 0.171.0", "0.171.0"));
        assert!(!below("2.1.400 (Claude Code)", "2.1.331"));
        assert!(below("2.1.9 (Claude Code)", "2.1.331"));
    }

    #[test]
    fn remote_access_reports_the_key_listener_relay_and_dropped_pairings() {
        use ox_host_web::admin::{DeviceClass, LegacyPairing, RelayHealth, Reply};
        let dir = std::path::Path::new("/private/host");
        let mut reply: Reply = serde_json::from_value(json!({
            "enabled": false, "devices": [], "pairing": null,
        }))
        .unwrap();
        let text = |lines: Vec<(Level, String)>| {
            lines
                .into_iter()
                .map(|(level, line)| format!("{level:?} {line}"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            text(remote_lines(dir, &reply, 0)),
            ["Ok paired devices: none", "Ok remote access: off"]
        );
        let origin = format!("iroh://{}", "a".repeat(64));
        reply.enabled = true;
        reply.iroh = Some(origin.clone());
        reply.iroh_relay = Some(RelayHealth {
            url: "https://relay.example./".into(),
            connected: true,
            error: None,
        });
        reply.legacy_tailscale = vec![LegacyPairing {
            id: String::new(),
            label: "Pocket".into(),
            class: DeviceClass::Phone,
            dropped_at: 0,
        }];
        let lines = text(remote_lines(dir, &reply, 0));
        assert!(
            lines.contains(&format!("Ok remote access: on, {origin}")),
            "{lines:?}"
        );
        assert!(lines.contains(&"Ok host key: /private/host/iroh-key.json".to_owned()));
        assert!(lines.contains(&"Ok home relay: https://relay.example./ connected".to_owned()));
        assert!(lines.contains(&format!(
            "Warn Pocket (phone): {}",
            ox_host_web::LEGACY_TAILSCALE_HELP
        )));
        reply.iroh_relay.as_mut().unwrap().connected = false;
        reply.iroh_relay.as_mut().unwrap().error = Some("timed out".into());
        let lines = text(remote_lines(dir, &reply, 0));
        assert!(
            lines.iter().any(|l| l
                .starts_with("Warn home relay: https://relay.example./ not connected (timed out)")),
            "{lines:?}"
        );
        reply.iroh_relay = None;
        assert!(
            text(remote_lines(dir, &reply, 0))
                .iter()
                .any(|l| l.starts_with("Warn home relay: none"))
        );
        reply.relay = Some(ox_host_web::relay::Status {
            url: Some(ox_host_web::relay::OX_RELAY.into()),
            gate: Some(ox_host_web::relay::OX_GATE.into()),
            last_vouch: Some(1_800_000_000),
            admitted_until: Some(1_802_592_000),
            vouched: 3,
            ..Default::default()
        });
        let lines = text(remote_lines(dir, &reply, 0));
        assert!(
            lines.contains(&"Ok relay: https://relay-hel1.oxstack.eu".to_owned()),
            "{lines:?}"
        );
        assert!(lines.contains(&"Ok admitted until: 2027-02-14 08:00 UTC".to_owned()));
        reply.relay.as_mut().unwrap().error = Some("the gate answered 401".into());
        assert!(
            text(remote_lines(dir, &reply, 0))
                .contains(&"Warn gate failed: the gate answered 401".to_owned())
        );
    }

    #[test]
    fn a_stopped_host_blocks_but_an_older_client_warns() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            socket: dir.path().join("host.sock"),
            state_dir: dir.path().join("state"),
        };
        let mut report = Report::default();
        assert!(!host(&paths, &mut report));
        assert_eq!(report.failures(), 1);

        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        for (name, out) in [
            ("codex", "codex-cli 0.1.0"),
            ("claude", "9.9.9 (Claude Code)"),
        ] {
            crate::executable::write(&bin.join(name), &format!("#!/bin/sh\necho '{out}'\n"));
        }
        let mut report = Report::default();
        stock_clients(&mut report, &[bin]);
        assert_eq!(report.failures(), 0);
        assert!(
            report
                .lines
                .iter()
                .any(|(l, t)| *l == Level::Warn && t.contains("codex-cli 0.1.0"))
        );

        let mut report = Report::default();
        stock_clients(&mut report, &[]);
        assert_eq!(report.failures(), 1);
    }

    #[test]
    fn stock_clients_passes_with_antigravity_only_or_opencode_only() {
        for (binary, version) in [("agy", "agy 0.1.0"), ("opencode", "opencode 2.0.0")] {
            let dir = tempfile::tempdir().unwrap();
            let bin = dir.path().join("bin");
            std::fs::create_dir(&bin).unwrap();
            crate::executable::write(&bin.join(binary), &format!("#!/bin/sh\necho '{version}'\n"));
            let mut report = Report::default();
            stock_clients(&mut report, &[bin]);
            assert_eq!(
                report.failures(),
                0,
                "{binary}-only host should not fail stock clients: {:?}",
                report.lines
            );
            assert!(
                report
                    .lines
                    .iter()
                    .any(|(level, text)| *level == Level::Ok
                        && text == &format!("{binary}: {version}")),
                "expected diagnostic version for {binary}: {:?}",
                report.lines
            );
        }
    }

    #[test]
    fn errors_are_listed_oldest_first_and_cut_to_the_last_n() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            socket: dir.path().join("s"),
            state_dir: dir.path().to_owned(),
        };
        let lines = |report: &Report| -> Vec<String> {
            report.lines.iter().map(|(_, t)| t.clone()).collect()
        };
        let mut report = Report::default();
        recent_errors(&paths, &mut report, 5);
        assert_eq!(lines(&report), ["host errors: none recorded"]);
        std::fs::write(
            dir.path().join(errlog::FILE),
            "100 first failure\n200 second failure\n300 third failure\n",
        )
        .unwrap();
        let mut report = Report::default();
        recent_errors(&paths, &mut report, 2);
        let shown = lines(&report);
        assert_eq!(shown[0], "host errors: last 2");
        assert!(shown[1].ends_with(": second failure"), "{shown:?}");
        assert!(shown[2].ends_with(": third failure"), "{shown:?}");
        assert_eq!(shown.len(), 3);
    }
}
