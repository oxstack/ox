//! Same-user administration for a host without a desktop session.
use ox_host_service::Paths;
use ox_host_web::{
    Grants,
    access::{self, Operation},
    admin::{self, DeviceClass, Request, Role},
};
use std::io;

const PAIR_USAGE: &str =
    "Usage: ox host pair [--terminal] [--worker-host] [--commands] [--window] [--json]
  Pairs by this host's own key. The connection is encrypted end to end to that key and goes
  directly between the devices when the networks allow, otherwise through a relay that cannot
  read it. Pairing turns remote access on.
  --terminal      also grant terminal access on this host to the device that redeems the invitation
  --worker-host   also let another OX host launch workers here with the same invitation
  --commands      also let another OX host's agents open shells and run commands here as
                  you, with no further prompt; combine with --worker-host for both
  --window        wait five minutes for a device that has this host's address to ask to pair,
                  with no code to carry; you approve each request
  --json          print machine-readable JSON output instead of the terminal QR block";

/// What `ox host pair` was asked for.
#[derive(Debug, PartialEq, Eq)]
pub enum PairRequest {
    /// An invitation that grants exactly this.
    Invitation(Grants),
    /// A pairing window.
    Window,
}

pub fn parse_pair_args(args: &[String]) -> Result<Option<PairRequest>, String> {
    let mut grants = Grants::DEVICE;
    let mut window = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{PAIR_USAGE}");
                return Ok(None);
            }
            "--terminal" => grants.terminal = true,
            "--worker-host" => grants.worker = true,
            "--commands" => grants.commands = true,
            "--window" => window = true,
            "--iroh" | "--for" | "--port" | "--listen-port" => {
                return Err(format!(
                    "{arg} is gone: OX pairs by the host's key now, not through Tailscale.\n{PAIR_USAGE}"
                ));
            }
            _ if ["--for=", "--port=", "--listen-port="]
                .iter()
                .any(|flag| arg.starts_with(flag)) =>
            {
                return Err(format!(
                    "{} is gone: OX pairs by the host's key now, not through Tailscale.\n{PAIR_USAGE}",
                    arg.split('=').next().unwrap_or(arg)
                ));
            }
            _ => return Err(PAIR_USAGE.into()),
        }
    }
    if window && (grants.terminal || grants.host_link()) {
        return Err(
            "--window takes no grants: you approve each request, and it pairs in the role it asks for."
                .into(),
        );
    }
    Ok(Some(if window {
        PairRequest::Window
    } else {
        PairRequest::Invitation(grants)
    }))
}

pub fn pair_cli(paths: &Paths, args: &[String]) -> Result<(), String> {
    let json_output = args.iter().any(|a| a == "--json");
    let filtered: Vec<String> = args
        .iter()
        .filter(|a| a.as_str() != "--json")
        .cloned()
        .collect();
    let Some(request) = parse_pair_args(&filtered)? else {
        return Ok(());
    };
    let reply = access::run(
        paths,
        match request {
            PairRequest::Window => Operation::OpenWindow,
            PairRequest::Invitation(grants) => Operation::Pair(grants),
        },
    )?
    .host;
    let origin = reply
        .iroh
        .clone()
        .ok_or("The host did not start answering on its key")?;
    let origin = reply
        .relay
        .as_ref()
        .map_or(origin.clone(), |relay| relay.share_origin(&origin));
    match request {
        PairRequest::Window => {
            reply
                .window
                .ok_or("The host did not open a pairing window")?;
            if json_output {
                println!(
                    "{}",
                    serde_json::json!({
                        "window": true,
                        "origin": origin,
                    })
                );
                return Ok(());
            }
            println!("Waiting five minutes for a device to pair.");
            println!(
                "On your phone, or in OX Desktop under Settings → Hosts → Pair a host, enter this address to ask to pair: {origin}"
            );
            println!(
                "A request waits for you here: approve it in OX Desktop or on a paired phone, or run `ox host pending` and `ox host approve <id> [--terminal]`."
            );
            println!("Anyone who has this address may ask. Nothing pairs until you approve it.");
        }
        PairRequest::Invitation(grants) => {
            let pairing = reply
                .pairing
                .ok_or("The host did not issue an invitation")?;
            if json_output {
                println!(
                    "{}",
                    serde_json::json!({
                        "url": pairing.sharing_url(),
                        "origin": origin,
                        "short_code": pairing.short_code,
                        "grants": grants,
                    })
                );
                return Ok(());
            }
            print!("{}", invitation_notes(grants));
            println!("{}", invitation_output(&pairing, Some(&origin))?);
        }
    }
    Ok(())
}

const REDEEM_USAGE: &str = "Usage: ox host redeem --stdin [--link-host] [--json]
  Redeem an OX host invitation (`ox://.../#pair=...` or `iroh://.../#pair=...`)
  read from standard input on this machine.
  --stdin         read the one-time invitation URL from standard input (required)
  --link-host     also link this computer's local OX session host for workers or commands
  --json          print a machine-readable JSON receipt (`device_paired`, `host_linked`, `notice`)";

pub fn redeem_cli(paths: &Paths, args: &[String]) -> Result<(), String> {
    use std::io::BufRead as _;

    let mut from_stdin = false;
    let mut link_host = false;
    let mut json_output = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{REDEEM_USAGE}");
                return Ok(());
            }
            "--stdin" => from_stdin = true,
            "--link-host" => link_host = true,
            "--json" => json_output = true,
            _ => return Err(REDEEM_USAGE.into()),
        }
    }
    if !from_stdin {
        return Err(
            "Pass the invitation URL on standard input with --stdin (never on the command line)."
                .into(),
        );
    }
    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    let invitation = line.trim().to_owned();
    if invitation.is_empty() {
        return Err("No invitation URL was given on standard input.".into());
    }
    let _ = ox_host_web::client::Invitation::parse(&invitation, "").map_err(|e| e.to_string())?;

    let device_res = ox_host_web::paired_hosts::pair_invitation(
        &invitation,
        "",
        &ox_host_web::paired_hosts::desktop_pairing_label(),
    );

    let should_link = match &device_res {
        Ok((_, Some(grants))) => link_host || grants.host_link(),
        Ok((_, None)) => link_host,
        Err(_) => link_host,
    };

    let link_res = if should_link {
        Some(access::status(paths).and_then(|_| {
            ox_host_web::admin::request(
                &paths.state_dir,
                &Request::WorkerLinks {
                    command: ox_host_web::admin::WorkerLinkAction::AddWorkerLink {
                        address: invitation.clone(),
                        code: String::new(),
                    },
                },
            )
            .map_err(|e| e.to_string())
            .and_then(|reply| {
                reply
                    .worker_links
                    .ok_or_else(|| "Update the local OX host to manage worker links.".into())
            })
        }))
    } else {
        None
    };

    let outcome = build_redeem_outcome(
        device_res
            .map(|(saved, _)| (saved.id, saved.name, saved.origin))
            .map_err(|e| e.to_string()),
        link_res,
        link_host,
        json_output,
    )?;

    if json_output {
        println!("{}", outcome.to_json());
    } else {
        println!("Paired {} ({})", outcome.name, outcome.origin);
        if let Some(notice) = outcome.notice {
            println!("{notice}");
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct RedeemOutcome {
    id: String,
    name: String,
    origin: String,
    device_paired: bool,
    host_linked: bool,
    notice: Option<String>,
    error: Option<String>,
}

impl RedeemOutcome {
    fn to_json(&self) -> serde_json::Value {
        let mut receipt = serde_json::json!({
            "id": self.id,
            "name": self.name,
            "origin": self.origin,
            "device_paired": self.device_paired,
            "host_linked": self.host_linked,
            "notice": self.notice,
        });
        if let Some(err) = &self.error {
            receipt["error"] = serde_json::Value::String(err.clone());
        }
        receipt
    }
}

fn build_redeem_outcome(
    device_res: Result<(String, String, String), String>,
    link_res: Option<Result<serde_json::Value, String>>,
    link_host: bool,
    json_output: bool,
) -> Result<RedeemOutcome, String> {
    match (device_res, link_res) {
        (Ok((id, name, origin)), None) => Ok(RedeemOutcome {
            id,
            name,
            origin,
            device_paired: true,
            host_linked: false,
            notice: None,
            error: None,
        }),
        (Ok((id, name, origin)), Some(Ok(_))) => Ok(RedeemOutcome {
            id,
            name,
            origin,
            device_paired: true,
            host_linked: true,
            notice: None,
            error: None,
        }),
        (Ok((_, _, _)), Some(Err(err))) if link_host && !json_output => {
            Err(format!("Desktop paired, but host link failed: {err}"))
        }
        (Ok((id, name, origin)), Some(Err(err))) => {
            let detail = if link_host {
                format!("Desktop paired, but host link failed: {err}")
            } else {
                format!("Host link failed: {err}")
            };
            Ok(RedeemOutcome {
                id,
                name,
                origin,
                device_paired: true,
                host_linked: false,
                notice: Some(detail.clone()),
                error: Some(detail),
            })
        }
        (Err(dev_err), Some(Ok(linked))) => {
            let id = linked["id"].as_str().unwrap_or_default().to_owned();
            let name = linked["name"].as_str().unwrap_or_default().to_owned();
            let origin = linked["origin"].as_str().unwrap_or_default().to_owned();
            let detail = format!("Linked session host (desktop pairing skipped: {dev_err})");
            Ok(RedeemOutcome {
                id,
                name,
                origin,
                device_paired: false,
                host_linked: true,
                notice: Some(detail.clone()),
                error: Some(detail),
            })
        }
        (Err(dev_err), Some(Err(link_err))) => {
            Err(format!("{dev_err}; host link also failed: {link_err}"))
        }
        (Err(dev_err), None) => Err(dev_err),
    }
}

/// What the operator should know about an invitation before handing it out.
fn invitation_notes(grants: Grants) -> String {
    let mut out = String::new();
    if grants.terminal {
        out.push_str(
            "This invitation grants terminal access on this host to the device that redeems it.\n",
        );
    }
    if grants.commands {
        out.push_str("It lets another OX host's agents open shells and run commands here as you, with no further prompt, like a saved SSH key. Every command is recorded in this host's host-commands.log. Turn it off later with ox host commands <device> off, or revoke the link.\n");
    }
    if grants.commands && !grants.worker {
        out.push_str("That host cannot launch workers here; add --worker-host for that.\nOn the other host, paste it in OX Desktop under Settings → Hosts → Pair a host, or under Worker links there.\n");
    }
    if grants.worker {
        out.push_str("It also lets another OX host launch workers here. The link starts with worker launches up to YOLO (subject to this host's mode policy), memory sync and session moves. Routine access is granted separately.\nTurn any of them off later in Worker links, or with ox host moves <device> off and ox host memory-sync <device> off.\nOn the other host, paste it in OX Desktop under Settings → Hosts → Pair a host, or under Worker links there.\n");
    }
    out.push_str("Scan this invitation with OX on your phone, or paste it in OX Desktop under Settings → Hosts → Pair a host. It expires in five minutes.\n");
    out
}

/// Turn the host's own key on or off as a way in, or say which it is.
pub fn iroh(paths: &Paths, args: &[String]) -> Result<(), String> {
    const USAGE: &str = "Usage: ox host iroh [on|off]";
    let reply = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => access::run(paths, Operation::Status)?,
        ["on"] => access::run(paths, Operation::Iroh(true))?,
        ["off"] => access::run(paths, Operation::Iroh(false))?,
        _ => return Err(USAGE.into()),
    }
    .host;
    match reply.iroh {
        Some(origin) => println!("Remote access by host key: {origin}"),
        None => println!("Remote access by host key: off"),
    }
    Ok(())
}

/// A QR code for terminal output. It keeps the quiet zone the QR encoder adds,
/// which is what lets a phone camera read the block characters on a screen.
fn qr(text: &str) -> Result<String, String> {
    let qr = qrcode::QrCode::new(text).map_err(|e| e.to_string())?;
    Ok(qr
        .render::<qrcode::render::unicode::Dense1x2>()
        .module_dimensions(1, 1)
        .build())
}

/// One short-lived invitation in every form a headless operator can carry:
/// the QR a phone scans, the full link to paste, and the address and manual
/// code to type. All three redeem the same invitation.
fn invitation_output(pairing: &admin::Pairing, origin: Option<&str>) -> Result<String, String> {
    let url = pairing.sharing_url();
    let mut out = qr(url)?;
    out.push_str("\n\nInvitation  ");
    out.push_str(url);
    if let Some(origin) = origin {
        out.push_str("\nAddress     ");
        out.push_str(origin);
    }
    if let Some(code) = pairing.short_code.as_deref() {
        out.push_str("\nCode        ");
        out.push_str(code);
    }
    Ok(out)
}

pub fn pending(paths: &Paths) -> Result<(), String> {
    let rows = access::status(paths).map_err(|e| e.to_string())?.pending;
    if rows.is_empty() {
        println!("No device is waiting to pair.");
    }
    for row in rows {
        println!(
            "{}  {}  {}{}",
            row.id,
            row.label,
            match (row.role, row.class) {
                (Role::Worker, _) | (_, DeviceClass::Host) => "worker host",
                (Role::Device, DeviceClass::Phone) => "phone",
                (Role::Device, DeviceClass::Desktop) => "desktop",
            },
            if row.approved {
                "  accepted, waiting for the device"
            } else {
                ""
            }
        );
    }
    Ok(())
}

pub fn approve(paths: &Paths, id: &str, terminal: bool) -> Result<(), String> {
    access::run(
        paths,
        Operation::ApprovePending {
            id: id.to_owned(),
            terminal,
        },
    )
    .map_err(|e| e.to_string())?;
    if terminal {
        println!(
            "Accepted with terminal access. The device collects its credential within a minute."
        );
    } else {
        println!("Accepted. The device collects its credential within a minute.");
    }
    Ok(())
}

pub fn confirm_terminal(paths: &Paths, enabled: Option<bool>) -> Result<(), String> {
    let reply = match enabled {
        Some(enabled) => access::run(paths, Operation::ConfirmTerminalStart(enabled))?.host,
        None => access::status(paths)?,
    };
    println!(
        "Confirm before starting remote terminals: {}",
        if reply.confirm_terminal_start {
            "on"
        } else {
            "off"
        }
    );
    Ok(())
}

pub fn pairing_expiry(paths: &Paths, args: &[String]) -> Result<(), String> {
    const EXPIRY_USAGE: &str = "Usage: ox host pairing-expiry [30d|never]";
    let setting = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["-h" | "--help"] => {
            println!("{EXPIRY_USAGE}");
            return Ok(());
        }
        [] => None,
        [raw] if raw.eq_ignore_ascii_case("never") => Some(None),
        [raw] => {
            let trimmed = raw
                .strip_suffix('d')
                .or_else(|| raw.strip_suffix('D'))
                .unwrap_or(raw);
            let days: u32 = trimmed.parse().map_err(|_| EXPIRY_USAGE.to_owned())?;
            if !(1..=3650).contains(&days) {
                return Err("Pairing expiry must be between 1 and 3650 days, or never.".into());
            }
            Some(Some(days))
        }
        _ => return Err(EXPIRY_USAGE.into()),
    };
    let reply = match setting {
        Some(days) => access::run(paths, Operation::PairingExpiry(days))?.host,
        None => access::status(paths)?,
    };
    match reply.pairing_expiry_days {
        Some(days) => println!("Operator pairing inactivity expiry: {days} days"),
        None => println!("Operator pairing inactivity expiry: never"),
    }
    Ok(())
}

pub fn deny(paths: &Paths, id: &str) -> Result<(), String> {
    access::run(paths, Operation::DenyPending { id: id.to_owned() }).map_err(|e| e.to_string())?;
    println!("Declined.");
    Ok(())
}

fn class_name(class: DeviceClass) -> &'static str {
    match class {
        DeviceClass::Host => "worker host",
        DeviceClass::Phone => "phone",
        DeviceClass::Desktop => "desktop",
    }
}

/// One line per pairing the host dropped because it used Tailscale.
pub fn legacy_lines(legacy: &[admin::LegacyPairing]) -> Vec<String> {
    legacy
        .iter()
        .map(|l| {
            format!(
                "{} ({}): {}",
                l.label,
                class_name(l.class),
                ox_host_web::LEGACY_TAILSCALE_HELP
            )
        })
        .collect()
}

pub fn devices(paths: &Paths) -> Result<(), String> {
    let reply = access::status(paths)?;
    if reply.devices.is_empty() {
        println!("No paired devices. Run ox host pair to add one.");
    }
    let now = ox_host_web::devices::now();
    for device in reply.devices {
        println!("{}  {}", device.id, device.title());
        println!("  {}", device.details(now));
        if let Some(worker) = &device.worker {
            println!(
                "  Launches {} · Ceiling {} · Memory sync {} · Session moves {} · Routines {} · Commands {}",
                if worker.may_launch { "on" } else { "off" },
                worker.ceiling.name(),
                if worker.may_sync_memory { "on" } else { "off" },
                if worker.may_accept_moves { "on" } else { "off" },
                if worker.may_manage_routines {
                    "on"
                } else {
                    "off"
                },
                if worker.may_run_commands { "on" } else { "off" },
            );
        } else {
            println!(
                "  Terminal {}",
                if device.terminal { "enabled" } else { "off" }
            );
        }
    }
    if !reply.legacy_tailscale.is_empty() {
        println!("Legacy Tailscale pairings");
        for entry in reply.legacy_tailscale {
            println!(
                "  {}  {} · {} · {}",
                entry.id,
                entry.label,
                entry.class.label(),
                entry.dropped(now)
            );
        }
        println!("{}", ox_host_web::LEGACY_TAILSCALE_HELP);
        println!("Run ox host dismiss-pairing <id> to remove an entry.");
    }
    Ok(())
}
fn match_device<'a>(rows: &'a [admin::Device], id: &str) -> Result<&'a admin::Device, String> {
    let mut matches = rows
        .iter()
        .filter(|d| d.id.starts_with(id) || d.label.eq_ignore_ascii_case(id));
    let device = matches
        .next()
        .filter(|_| !id.is_empty())
        .ok_or("Unknown device. Run ox host devices to list names and IDs.")?;
    if matches.next().is_some() {
        return Err("Several devices match. Use a longer ID prefix.".into());
    }
    Ok(device)
}
pub fn rename(paths: &Paths, id: &str, label: &str) -> Result<(), String> {
    let devices = access::status(paths)?.devices;
    let device = match_device(&devices, id)?;
    admin::request(
        &paths.state_dir,
        &Request::RenameDevice {
            id: device.id.clone(),
            label: label.to_owned(),
        },
    )
    .map_err(|error| error.to_string())?;
    println!("Renamed device to {}.", label.trim());
    Ok(())
}

pub fn dismiss_pairing(paths: &Paths, id: &str) -> Result<(), String> {
    let reply = access::status(paths)?;
    let mut matches = reply
        .legacy_tailscale
        .iter()
        .filter(|entry| !id.is_empty() && entry.id.starts_with(id));
    let entry = matches
        .next()
        .ok_or("Unknown legacy pairing. Run ox host devices to list IDs.")?;
    if matches.next().is_some() {
        return Err("Several legacy pairings match. Use a longer ID prefix.".into());
    }
    admin::request(
        &paths.state_dir,
        &Request::DismissLegacyPairing {
            id: entry.id.clone(),
        },
    )
    .map_err(|error| error.to_string())?;
    println!("Removed legacy pairing for {}.", entry.label);
    Ok(())
}

pub fn terminal(paths: &Paths, id: &str, enabled: bool) -> Result<(), String> {
    let devices = access::status(paths)?.devices;
    let device = match_device(&devices, id)?;
    admin::request(
        &paths.state_dir,
        &Request::TerminalGrant {
            id: device.id.clone(),
            enabled,
        },
    )
    .map_err(|e| e.to_string())?;
    println!(
        "Terminal access {} for {}.",
        if enabled { "enabled" } else { "disabled" },
        device.label
    );
    Ok(())
}
pub fn revoke(paths: &Paths, id: &str) -> Result<(), String> {
    let devices = access::status(paths)?.devices;
    let device = match_device(&devices, id)?;
    admin::request(
        &paths.state_dir,
        &Request::Revoke {
            id: device.id.clone(),
        },
    )
    .map_err(|e| e.to_string())?;
    println!("Revoked {}.", device.label);
    Ok(())
}

/// Grant or revoke a paired worker host's access to this host's non-local memories.
pub fn memory_sync(paths: &Paths, id: &str, enabled: bool) -> Result<(), String> {
    let devices = access::status(paths)?.devices;
    let device = match_device(&devices, id)?;
    let grant = device
        .worker
        .clone()
        .ok_or("That device is not a worker host link.")?;
    admin::request(
        &paths.state_dir,
        &Request::WorkerAccess {
            id: device.id.clone(),
            may_launch: grant.may_launch,
            ceiling: grant.ceiling,
            before: grant,
            may_sync_memory: Some(enabled),
            may_accept_moves: None,
        },
    )
    .map_err(|e| e.to_string())?;
    println!(
        "Memory sync {} for {}.",
        if enabled { "enabled" } else { "disabled" },
        device.label
    );
    Ok(())
}

/// Grant or revoke routine access from a linked worker host.
pub fn routine_access(paths: &Paths, id: &str, enabled: bool) -> Result<(), String> {
    let devices = access::status(paths)?.devices;
    let device = match_device(&devices, id)?;
    let before = device
        .worker
        .clone()
        .ok_or("That device is not a worker host link.")?;
    admin::request(
        &paths.state_dir,
        &Request::RoutineAccess {
            id: device.id.clone(),
            before,
            enabled,
        },
    )
    .map_err(|error| error.to_string())?;
    println!(
        "Routine access {} for {}.",
        if enabled { "enabled" } else { "disabled" },
        device.label
    );
    Ok(())
}

/// Let a linked host's agents run commands here, or stop them. Off ends
/// the shells the link has open.
pub fn command_access(paths: &Paths, id: &str, enabled: bool) -> Result<(), String> {
    let devices = access::status(paths)?.devices;
    let device = match_device(&devices, id)?;
    let before = device
        .worker
        .clone()
        .ok_or("That device is not a host link.")?;
    admin::request(
        &paths.state_dir,
        &Request::CommandAccess {
            id: device.id.clone(),
            before,
            enabled,
        },
    )
    .map_err(|error| {
        let error = error.to_string();
        if error.contains("command_access") {
            "This host's OX service does not know command grants yet. Update OX on this host."
                .to_owned()
        } else {
            error
        }
    })?;
    println!(
        "Commands {} for {}.{}",
        if enabled { "allowed" } else { "turned off" },
        device.label,
        if enabled {
            " Its agents may run commands here as you, with no further prompt."
        } else {
            " Its open shells were ended."
        }
    );
    Ok(())
}

/// Let a paired worker host move sessions to this host, or stop it.
pub fn session_moves(paths: &Paths, id: &str, enabled: bool) -> Result<(), String> {
    let devices = access::status(paths)?.devices;
    let device = match_device(&devices, id)?;
    let grant = device
        .worker
        .clone()
        .ok_or("That device is not a worker host link.")?;
    admin::request(
        &paths.state_dir,
        &Request::WorkerAccess {
            id: device.id.clone(),
            may_launch: grant.may_launch,
            ceiling: grant.ceiling,
            before: grant,
            may_sync_memory: None,
            may_accept_moves: Some(enabled),
        },
    )
    .map_err(|e| e.to_string())?;
    println!(
        "Session moves {} for {}.",
        if enabled { "enabled" } else { "disabled" },
        device.label
    );
    Ok(())
}

const PUSH_HELP: &str = "ox host push [on|off]
ox host push service [default|ORIGIN]

Show or change whether this host sends push alerts to paired phones that
turned them on, and through which service. The built-in service is used
unless another HTTPS origin is named.";

pub fn push(paths: &Paths, args: &[String]) -> io::Result<()> {
    use ox_host_web::push_service::{DEFAULT_ORIGIN, Edit, is_built_in_origin};
    if matches!(args, [flag] if matches!(flag.as_str(), "-h" | "--help")) {
        println!("{PUSH_HELP}");
        return Ok(());
    }
    access::status(paths).map_err(io::Error::other)?;
    let request = |edit| {
        admin::request(&paths.state_dir, &Request::PushService { edit })?
            .push_service
            .ok_or_else(|| io::Error::other("Update the running OX host to change push alerts."))
    };
    let before = request(None)?;
    let mut after = before.clone();
    match args {
        [] => (),
        [state] if state == "on" => after.enabled = true,
        [state] if state == "off" => after.enabled = false,
        [service] if service == "service" => (),
        [service, origin] if service == "service" => {
            after.origin = if origin == "default" {
                DEFAULT_ORIGIN.into()
            } else {
                origin.clone()
            };
        }
        _ => return Err(io::Error::other(PUSH_HELP)),
    }
    let service = if after == before {
        before
    } else {
        request(Some(Edit { before, after }))?
    };
    println!(
        "Push alerts are {} for this host.",
        if service.enabled { "on" } else { "off" }
    );
    println!(
        "Service: {}{}",
        service.origin,
        if service.credential {
            " (relay with a host credential)"
        } else if is_built_in_origin(&service.origin) {
            " (built in)"
        } else {
            ""
        }
    );
    Ok(())
}

pub(crate) const RELAY_HELP: &str = "ox host relay
ox host relay use ox|public
ox host relay set URL [--gate ORIGIN] [--token-stdin]
ox host relay off

Show or choose the iroh relay this host uses as its home.

ox (the default): the OX relay in Helsinki, https://relay-hel1.oxstack.eu.
The host uses it while the OX gate admits its key: a phone running OX
vouches for the hosts it uses, and an admitted host vouches for its paired
devices, the key it dials with and the worker hosts it links to, for as long
as its own admission lasts. Until then the host uses iroh's public relays.

public: iroh's public relays only, and no request to any gate. off is the
same.

set: your own relay. The host vouches at the relay's gate with the operator
token for its own keys and those of its paired devices and linked hosts,
every day and whenever one is added. The gate of
https://relay-hel1.oxstack.eu is https://gate.oxstack.eu; any other relay
needs --gate. The token is read from standard input with --token-stdin, or
asked for without echo. It is stored in the host state directory with mode
0600 and never shown. use own returns to the relay already set.

With the OX relay or your own, devices that pair admit themselves at the gate
for a few minutes, and the host falls back to iroh's public relays while its
relay cannot be reached.";

/// What `ox host relay` was asked for, before the token is read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RelayArgs {
    Show,
    Off,
    Use(ox_host_web::relay::Choice),
    Set {
        url: String,
        gate: Option<String>,
        token_stdin: bool,
    },
}

pub(crate) fn parse_relay_args(args: &[String]) -> Result<RelayArgs, String> {
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => Ok(RelayArgs::Show),
        ["off"] => Ok(RelayArgs::Off),
        ["use", choice] => match choice {
            "ox" | "helsinki" => Ok(RelayArgs::Use(ox_host_web::relay::Choice::Ox)),
            "public" | "n0" => Ok(RelayArgs::Use(ox_host_web::relay::Choice::Public)),
            "own" => Ok(RelayArgs::Use(ox_host_web::relay::Choice::Own)),
            _ => Err(RELAY_HELP.into()),
        },
        ["set", url, ref rest @ ..] if !url.starts_with('-') => {
            let mut gate = None;
            let mut token_stdin = false;
            let mut rest = rest.iter();
            while let Some(flag) = rest.next() {
                match *flag {
                    "--gate" if gate.is_none() => {
                        gate = Some(rest.next().ok_or(RELAY_HELP)?.to_string())
                    }
                    "--token-stdin" if !token_stdin => token_stdin = true,
                    _ => return Err(RELAY_HELP.into()),
                }
            }
            Ok(RelayArgs::Set {
                url: url.to_owned(),
                gate,
                token_stdin,
            })
        }
        _ => Err(RELAY_HELP.into()),
    }
}

/// One line from standard input, or from the terminal without echo.
fn read_token(from_stdin: bool) -> io::Result<String> {
    use std::io::{BufRead as _, IsTerminal as _, Write as _};
    let stdin = io::stdin();
    if !from_stdin && !stdin.is_terminal() {
        return Err(io::Error::other(
            "Pass the operator token on standard input with --token-stdin.",
        ));
    }
    let mut line = String::new();
    if from_stdin {
        stdin.lock().read_line(&mut line)?;
    } else {
        eprint!("Operator token: ");
        io::stderr().flush()?;
        let mut saved: libc::termios = unsafe { std::mem::zeroed() };
        let hidden = unsafe { libc::tcgetattr(0, &mut saved) } == 0 && {
            let mut quiet = saved;
            quiet.c_lflag &= !libc::ECHO;
            unsafe { libc::tcsetattr(0, libc::TCSANOW, &quiet) == 0 }
        };
        let read = stdin.lock().read_line(&mut line);
        if hidden {
            unsafe { libc::tcsetattr(0, libc::TCSANOW, &saved) };
        }
        eprintln!();
        read?;
    }
    let token = line.trim().to_owned();
    if token.is_empty() {
        return Err(io::Error::other("No operator token was given."));
    }
    Ok(token)
}

pub fn relay(paths: &Paths, args: &[String]) -> io::Result<()> {
    use ox_host_web::relay::{Edit, default_gate};
    if matches!(args, [flag] if matches!(flag.as_str(), "-h" | "--help")) {
        println!("{RELAY_HELP}");
        return Ok(());
    }
    let edit = match parse_relay_args(args).map_err(io::Error::other)? {
        RelayArgs::Show => None,
        RelayArgs::Off => Some(Edit::Off),
        RelayArgs::Use(choice) => Some(Edit::Use { choice }),
        RelayArgs::Set {
            url,
            gate,
            token_stdin,
        } => {
            // Refuse a missing gate before asking for the token.
            let gate = match gate {
                Some(gate) => gate,
                None => default_gate(&url)
                    .ok_or_else(|| {
                        io::Error::other("Name the relay's gate with --gate https://<name>.")
                    })?
                    .to_owned(),
            };
            Some(Edit::Set {
                url,
                gate,
                token: read_token(token_stdin)?,
            })
        }
    };
    access::status(paths).map_err(io::Error::other)?;
    let reply = admin::request(&paths.state_dir, &Request::Relay { edit })?;
    let status = reply
        .relay
        .ok_or_else(|| io::Error::other("Update the running OX host to set its relay."))?;
    println!("Choice: {}", status.chosen().label());
    for line in status.lines() {
        println!("{line}");
    }
    if status.chosen() != ox_host_web::relay::Choice::Public {
        match &reply.iroh_relay {
            Some(home) => println!(
                "Home relay: {} {}",
                home.url,
                if home.connected {
                    "connected"
                } else {
                    "not connected"
                }
            ),
            None => println!("Home relay: none while remote access is off"),
        }
    }
    Ok(())
}

pub fn profile(paths: &Paths, kind: &str, args: &[String]) -> io::Result<()> {
    use ox_host_web::host_profile::Edit;
    if matches!(args, [flag] if matches!(flag.as_str(), "-h" | "--help")) {
        println!("Usage: ox host name [NAME] or ox host labels [set LABEL…]");
        return Ok(());
    }
    access::status(paths).map_err(io::Error::other)?;
    let request = |edit| {
        admin::request(&paths.state_dir, &Request::HostProfile { edit })?
            .profile
            .ok_or_else(|| {
                io::Error::other("Update the running OX host to edit its name and labels.")
            })
    };
    let before = request(None)?;
    let mut after = before.clone();
    match (kind, args) {
        ("name", [name]) => after.name = name.clone(),
        ("name", []) | ("labels", []) => (),
        ("labels", [set, labels @ ..]) if set == "set" => after.labels = labels.to_vec(),
        _ => {
            return Err(io::Error::other(
                "Usage: ox host name [NAME] or ox host labels [set LABEL…]",
            ));
        }
    }
    let profile = if after == before {
        before
    } else {
        request(Some(Edit {
            before,
            after: after.normalized()?,
        }))?
    };
    if kind == "name" {
        println!(
            "{}",
            if profile.name.is_empty() {
                sysinfo::System::host_name().unwrap_or_default()
            } else {
                profile.name
            }
        );
    } else {
        println!("{}", profile.labels.join(", "));
    }
    Ok(())
}

pub fn mode_policy(paths: &Paths, args: &[String]) -> io::Result<()> {
    use ox_desk_core::host_policy::HostPolicy;
    const HELP: &str = "ox host policy [set POLICY]

Policies: follow-interface (default), default-read, default-write, default-classifier, default-yolo, yolo-asks-every-time (always-* aliases also accepted).";
    let policy = match args {
        [help] if help == "--help" || help == "-h" => {
            println!("{HELP}");
            return Ok(());
        }
        [] => HostPolicy::read(&paths.state_dir)?,
        [set, name] if set == "set" => {
            let policy = HostPolicy::parse(name)?;
            policy.save(&paths.state_dir)?;
            policy
        }
        _ => return Err(io::Error::other(HELP)),
    };
    println!("{}", policy.label());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_arguments_name_a_url_an_optional_gate_and_where_the_token_comes_from() {
        let parse = |words: &[&str]| {
            parse_relay_args(&words.iter().map(|w| w.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(parse(&[]), Ok(RelayArgs::Show));
        assert_eq!(parse(&["off"]), Ok(RelayArgs::Off));
        use ox_host_web::relay::Choice;
        assert_eq!(parse(&["use", "ox"]), Ok(RelayArgs::Use(Choice::Ox)));
        assert_eq!(
            parse(&["use", "public"]),
            Ok(RelayArgs::Use(Choice::Public))
        );
        assert_eq!(parse(&["use", "own"]), Ok(RelayArgs::Use(Choice::Own)));
        assert_eq!(
            parse(&["set", "https://relay-hel1.oxstack.eu"]),
            Ok(RelayArgs::Set {
                url: "https://relay-hel1.oxstack.eu".into(),
                gate: None,
                token_stdin: false
            })
        );
        assert_eq!(
            parse(&[
                "set",
                "https://relay.example",
                "--token-stdin",
                "--gate",
                "https://gate.example"
            ]),
            Ok(RelayArgs::Set {
                url: "https://relay.example".into(),
                gate: Some("https://gate.example".into()),
                token_stdin: true
            })
        );
        for refused in [
            &["set"][..],
            &["set", "--gate", "https://gate.example"],
            &["set", "https://relay.example", "--gate"],
            &["set", "https://relay.example", "--token", "secret"],
            &[
                "set",
                "https://relay.example",
                "--token-stdin",
                "--token-stdin",
            ],
            &["on"],
            &["off", "now"],
            &["use"],
            &["use", "elsewhere"],
            &["use", "ox", "now"],
        ] {
            assert!(parse(refused).is_err(), "{refused:?}");
        }
    }

    fn args(words: &[&str]) -> Result<Option<PairRequest>, String> {
        parse_pair_args(&words.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn pair_flags_combine_into_the_grants_of_one_invitation() {
        let grants = |words: &[&str]| match args(words).unwrap().unwrap() {
            PairRequest::Invitation(grants) => grants,
            PairRequest::Window => panic!("expected an invitation"),
        };
        assert_eq!(grants(&[]), Grants::DEVICE);
        assert_eq!(
            grants(&["--terminal"]),
            Grants {
                terminal: true,
                ..Grants::DEVICE
            }
        );
        // A worker host invitation pairs a device too, so the same invitation
        // pasted in Desktop's Pair a host links both.
        assert_eq!(grants(&["--worker-host"]), access::WORKER_HOST);
        assert_eq!(
            grants(&["--terminal", "--worker-host"]),
            Grants {
                device: true,
                terminal: true,
                worker: true,
                commands: false,
            }
        );
        assert_eq!(
            grants(&["--worker-host", "--terminal"]),
            grants(&["--terminal", "--worker-host"])
        );
        // Commands are their own grant of a host link, with or without
        // workers, and never imply them.
        assert_eq!(
            grants(&["--commands"]),
            admin::host_invitation(false, true).unwrap()
        );
        assert_eq!(
            grants(&["--commands", "--worker-host"]),
            admin::host_invitation(true, true).unwrap()
        );
        assert!(args(&["--window", "--commands"]).is_err());
        assert_eq!(args(&["--window"]).unwrap(), Some(PairRequest::Window));
        assert!(args(&["--window", "--terminal"]).is_err());
        assert!(args(&["--window", "--worker-host"]).is_err());
        assert!(args(&["--help"]).unwrap().is_none());
        assert!(args(&["--bogus"]).is_err());
    }

    #[test]
    fn tailscale_flags_are_refused_with_the_reason() {
        for removed in [
            &["--iroh"][..],
            &["--for", "you@example.com"],
            &["--for=you@example.com"],
            &["--port", "9443"],
            &["--port=9443"],
            &["--listen-port", "49100"],
            &["--listen-port=49100"],
            &["--worker-host", "--iroh"],
        ] {
            let error = args(removed).unwrap_err();
            assert!(
                error.contains("not through Tailscale"),
                "{removed:?}: {error}"
            );
        }
    }

    #[test]
    fn invitation_notes_name_every_grant() {
        let plain = invitation_notes(Grants::DEVICE);
        assert!(!plain.contains("terminal") && !plain.contains("workers"));
        let both = invitation_notes(Grants {
            device: true,
            terminal: true,
            worker: true,
            commands: false,
        });
        assert!(both.contains("terminal access") && both.contains("launch workers"));
        assert!(!both.contains("run commands"));
        let commands = invitation_notes(admin::host_invitation(false, true).unwrap());
        assert!(commands.contains("run commands here as you"));
        assert!(commands.contains("cannot launch workers"));
        assert!(!commands.contains("terminal access"));
    }

    #[test]
    fn dropped_tailscale_pairings_print_the_helper() {
        let lines = legacy_lines(&[admin::LegacyPairing {
            id: String::new(),
            label: "Pocket".into(),
            class: DeviceClass::Phone,
            dropped_at: 0,
        }]);
        assert_eq!(
            lines,
            [format!(
                "Pocket (phone): {}",
                ox_host_web::LEGACY_TAILSCALE_HELP
            )]
        );
    }

    fn invitation() -> admin::Pairing {
        admin::Pairing {
            short_code: Some("1A2B-3C4D-5E6F".into()),
            url: format!("{ORIGIN}/#pair=secret"),
            qr_svg: String::new(),
            share: None,
            expires_at: 0,
            grants: Grants::DEVICE,
        }
    }

    const ORIGIN: &str = "iroh://5f0b2a6c7d8e9f001122334455667788990011223344556677889900aabbccdd";

    #[test]
    fn an_invitation_prints_one_qr_and_both_manual_forms() {
        let pairing = invitation();
        let output = invitation_output(&pairing, Some(ORIGIN)).unwrap();

        // The QR is the invitation itself, not the bare address: scanning it
        // carries the secret into the phone's pairing form.
        assert!(output.contains(&qr(&pairing.url).unwrap()));
        assert!(!output.contains(&qr(ORIGIN).unwrap()));
        assert!(output.contains(&format!("\n\nInvitation  {ORIGIN}/#pair=secret")));
        assert!(output.contains(&format!("\nAddress     {ORIGIN}")));
        assert!(output.contains("\nCode        1A2B-3C4D-5E6F"));
    }

    #[test]
    fn an_invitation_without_a_short_code_or_origin_still_prints_its_link() {
        let pairing = admin::Pairing {
            short_code: None,
            ..invitation()
        };
        let output = invitation_output(&pairing, None).unwrap();
        assert!(output.contains(&qr(&pairing.url).unwrap()));
        assert!(output.contains(&format!("\nInvitation  {ORIGIN}/#pair=secret")));
        assert!(!output.contains("\nAddress"));
        assert!(!output.contains("\nCode"));
    }

    #[test]
    fn redeem_cli_requires_stdin_and_rejects_url_in_argv() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            state_dir: dir.path().join("state"),
            socket: dir.path().join("runtime/host.sock"),
        };
        assert!(redeem_cli(&paths, &["--help".into()]).is_ok());
        // Refuses missing --stdin so invitation secrets are never accepted via argv.
        let missing_stdin = redeem_cli(&paths, &["--json".into()]).unwrap_err();
        assert!(missing_stdin.contains("--stdin"), "{missing_stdin}");
        assert!(redeem_cli(&paths, &[format!("{ORIGIN}/#pair=secret")]).is_err());
    }

    #[test]
    fn redeem_json_emits_structured_receipt_on_both_partial_failure_directions() {
        // 1. `redeem --stdin --link-host --json`: Desktop pairing succeeds (`device_paired: true`),
        //    explicit host link fails -> must return structured JSON receipt instead of aborting!
        let outcome = build_redeem_outcome(
            Ok(("host-123".into(), "GPU Box".into(), ORIGIN.into())),
            Some(Err("local host daemon is not running".into())),
            true,
            true,
        )
        .expect("json mode must emit structured partial receipt");
        let receipt = outcome.to_json();
        assert_eq!(receipt["id"], "host-123");
        assert_eq!(receipt["name"], "GPU Box");
        assert_eq!(receipt["origin"], ORIGIN);
        assert_eq!(receipt["device_paired"], true);
        assert_eq!(receipt["host_linked"], false);
        assert!(
            receipt["notice"]
                .as_str()
                .unwrap()
                .contains("Desktop paired, but host link failed: local host daemon is not running"),
            "{receipt}"
        );
        assert!(
            receipt["error"]
                .as_str()
                .unwrap()
                .contains("local host daemon is not running"),
            "{receipt}"
        );

        // Non-JSON CLI mode with explicit `--link-host` still surfaces an error exit.
        let cli_err = build_redeem_outcome(
            Ok(("host-123".into(), "GPU Box".into(), ORIGIN.into())),
            Some(Err("local host daemon is not running".into())),
            true,
            false,
        )
        .unwrap_err();
        assert!(cli_err.contains("Desktop paired, but host link failed"));

        // 2. Opposite direction (`device_paired: false, host_linked: true`) also emits structured JSON.
        let reverse = build_redeem_outcome(
            Err("desktop store locked".into()),
            Some(Ok(serde_json::json!({
                "id": "host-456",
                "name": "Headless Box",
                "origin": ORIGIN,
            }))),
            true,
            true,
        )
        .expect("reverse partial receipt");
        let rev_json = reverse.to_json();
        assert_eq!(rev_json["device_paired"], false);
        assert_eq!(rev_json["host_linked"], true);
        assert!(
            rev_json["notice"]
                .as_str()
                .unwrap()
                .contains("desktop store locked")
        );
        assert!(
            rev_json["error"]
                .as_str()
                .unwrap()
                .contains("desktop store locked")
        );
    }
}
