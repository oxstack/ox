//! Delegate desktop and session host commands to packaged companion binaries.
use crate::provider::RelayError;
use std::{
    env,
    ffi::OsString,
    io,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::PathBuf,
    process::{Command, Stdio},
};

pub(crate) fn run(args: &[OsString]) -> Result<u8, RelayError> {
    let usage = "Usage: ox desktop [--] [directory] | ox desktop --client-only";
    let client_only = matches!(args,[flag] if flag=="--client-only");
    let project = match args {
        [] => env::current_dir()?,
        [_] if client_only => env::current_dir()?,
        [flag] if flag == "-h" || flag == "--help" => {
            println!(
                "{usage}\nOpen the project in OX Desktop. With no directory, use the current directory."
            );
            return Ok(0);
        }
        [path] if !path.as_encoded_bytes().starts_with(b"-") => PathBuf::from(path),
        [dash, path] if dash == "--" => PathBuf::from(path),
        _ => return Err(usage.into()),
    };
    let directory = project
        .canonicalize()
        .map_err(|e| format!("Cannot open {}: {e}", project.display()))?;
    if !directory.is_dir() {
        return Err(format!("{} is not a directory", directory.display()).into());
    }
    let binary = companion("ox-desktop")?;
    let mut command = Command::new(&binary);
    if client_only {
        command.arg("--client-only");
    } else {
        command.arg(&directory);
    }
    command
        .current_dir(&directory)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("Could not launch {}: {e}", binary.display()),
            )
        })?;
    Ok(0)
}

pub(crate) fn companion(program: &str) -> Result<PathBuf, RelayError> {
    let sibling = env::current_exe()?.with_file_name(program);
    let mut candidates = vec![sibling];
    if let Some(path) = env::var_os("PATH") {
        candidates.extend(
            env::split_paths(&path)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(program)),
        );
    }
    #[cfg(target_os = "macos")]
    {
        let bundle = PathBuf::from("Applications/OX Desktop.app/Contents/MacOS").join(program);
        if let Some(home) = env::var_os("HOME") {
            candidates.push(PathBuf::from(home).join(&bundle));
        }
        candidates.push(PathBuf::from("/").join(&bundle));
    }
    candidates
        .into_iter()
        .find(|path| {
            path.metadata().is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
        .ok_or_else(|| {
            format!("Install the OX desktop package containing {program} using the installer’s --desktop option.").into()
        })
}

const HOST_COMMANDS: &[&str] = &[
    "install",
    "status",
    "doctor",
    "pair",
    "redeem",
    "iroh",
    "relay",
    "pending",
    "approve",
    "deny",
    "devices",
    "rename",
    "dismiss-pairing",
    "policy",
    "name",
    "labels",
    "push",
    "project",
    "update",
    "revoke",
    "terminal",
    "confirm-terminal",
    "pairing-expiry",
    "routine-access",
    "memory-sync",
    "moves",
    "commands",
    "restart",
    "stop",
    "uninstall",
];

const HOST_USAGE: &str = "Usage: ox host COMMAND
  install                   start the session host at login
  status                    show whether the host and its login service run
  ssh <user@host> [opts]    bootstrap OX over SSH (if needed) and auto-pair over Iroh QUIC
  pair [--terminal] [--worker-host] [--commands] [--json]
                            turn on remote access by this host’s key and print a QR code,
                            address and code; --terminal adds terminal access,
                            --worker-host lets another OX host launch workers here too,
                            --commands lets its agents run commands here unattended,
                            --json prints machine-readable JSON instead of the QR block
  pair --window [--json]    wait five minutes for a device with this host’s address to ask to pair
  redeem --stdin [--link-host] [--json]
                            redeem a host invitation URL from standard input locally
                            (--link-host also links this computer’s session host; --json outputs JSON)
  iroh [on|off]             show, start or stop remote access by this host’s own key
  relay [set URL [--gate ORIGIN] [--token-stdin] | off]
                            show or set this host’s own iroh relay and its operator token
  pending                   list devices waiting to pair through a window
  approve <request-id>      accept one of them, registering the device
  deny <request-id>         refuse it
  update [setting]          install when idle or set automatic, download, manual, stable or dev
  name [NAME]               show or change this host’s display name
  project [list | add DIR | remove DIR]  manage registered checkouts
  labels [set LABEL…]       show or replace placement labels
  push [on | off | service ORIGIN]  show or change push alerts to paired phones
  policy [set POLICY]       show or change the host mode policy
  devices                   list paired devices and their IDs
  rename <device> <name>    change the label shown for a paired device
  dismiss-pairing <id>      remove an entry for a dropped Tailscale pairing
  terminal <device> on|off  change a paired device’s terminal grant
  confirm-terminal [on|off] show or require command review before starting paired remote terminals
  pairing-expiry [30d|never]
                            show or set inactivity expiry for paired operator devices (default 30d)
  revoke <device-id>        disconnect a paired device
  routine-access DEV on|off  grant or revoke a worker link’s access to routines
  memory-sync [<device> on|off]
                            sync non-local memories with workers, or change a worker link’s memory-sync grant
  moves <device> on|off     change whether a worker link may move sessions to this host
  commands <device> on|off  let a linked host’s agents run commands here, or stop them
  doctor [--errors N]       check the host, remote access by its key, paired devices and stock clients
  restart [--timeout SECS]  let running turns finish, then start the installed host (after an update)
  stop                      stop the host now; running turns are interrupted
  uninstall [--purge]       remove the login service; --purge also deletes OX host state.
                            Codex and Claude Code sessions and sign-ins are never touched.";

pub(crate) fn host(args: &[OsString]) -> Result<u8, RelayError> {
    match args.first().and_then(|a| a.to_str()) {
        Some("ssh") => crate::host_ssh::run(&args[1..]),
        Some(command) if HOST_COMMANDS.contains(&command) => {
            Err(Command::new(companion("ox-host")?).args(args).exec().into())
        }
        None | Some("-h" | "--help" | "help") => {
            println!("{HOST_USAGE}");
            Ok(0)
        }
        _ => Err(HOST_USAGE.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_wrapper_delegates_the_pairing_commands_its_output_names() {
        for command in [
            "pair",
            "redeem",
            "iroh",
            "relay",
            "pending",
            "approve",
            "deny",
            "devices",
            "terminal",
            "confirm-terminal",
            "pairing-expiry",
            "routine-access",
            "memory-sync",
            "moves",
            "commands",
            "revoke",
            "rename",
            "dismiss-pairing",
        ] {
            assert!(
                HOST_COMMANDS.contains(&command),
                "ox host {command} is not delegated to ox-host"
            );
            assert!(HOST_USAGE.contains(command), "ox host help omits {command}");
        }
    }
}
