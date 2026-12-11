use super::{child_path, ox};
use serde::Deserialize;
use std::process::{Command, Stdio};

fn output(args: &[&str]) -> Result<Vec<u8>, String> {
    output_with_stdin(args, Stdio::null())
}

fn output_with_stdin(args: &[&str], stdin: Stdio) -> Result<Vec<u8>, String> {
    let reply = Command::new(ox())
        .args(args)
        .env("PATH", child_path())
        .stdin(stdin)
        .output()
        .map_err(|e| format!("Could not start the companion ox executable: {e}"))?;
    if !reply.status.success() {
        let detail = String::from_utf8_lossy(&reply.stderr);
        return Err(if detail.trim().is_empty() {
            format!("ox {} failed ({}).", args.join(" "), reply.status)
        } else {
            detail.trim().to_owned()
        });
    }
    Ok(reply.stdout)
}

pub fn companion() -> Result<String, String> {
    let raw = output(&["--version"])?;
    let version = std::str::from_utf8(&raw)
        .ok()
        .and_then(|text| text.trim().strip_prefix("ox "))
        .filter(|v| !v.is_empty() && !v.contains(char::is_whitespace));
    version
        .map(str::to_owned)
        .ok_or_else(|| "Could not read the companion ox version.".into())
}

#[derive(Deserialize)]
pub struct Update {
    pub installed: String,
    pub available: Option<String>,
}

pub fn check() -> Result<Update, String> {
    serde_json::from_slice(&output(&["update", "--check", "--json"])?)
        .map_err(|_| "Could not read the update check from ox.".into())
}

#[cfg(target_os = "macos")]
#[derive(Deserialize)]
pub struct FinderInstall {
    pub bundle: std::path::PathBuf,
    pub store: std::path::PathBuf,
}

#[cfg(target_os = "macos")]
pub fn finder_install() -> Option<FinderInstall> {
    serde_json::from_slice(&output(&["update", "--desktop-update-location"]).ok()?).ok()?
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct Candidate {
    pub version: String,
    pub digest: String,
}

pub fn stage(background: bool) -> Result<Option<Candidate>, String> {
    let mut args = vec!["update", "--stage-desktop"];
    if background {
        args.push("--background");
    }
    serde_json::from_slice(&output(&args)?).map_err(|e| e.to_string())
}

pub fn apply(candidate: &Candidate) -> Result<(), String> {
    output(&[
        "update",
        "--apply-desktop",
        &candidate.version,
        &candidate.digest,
    ])
    .map(|_| ())
}

pub fn apply_if_idle(
    candidate: &Candidate,
    reservation: super::IdleReservation,
) -> Result<bool, String> {
    let mut args = vec![
        "update",
        "--try-apply-desktop",
        &candidate.version,
        &candidate.digest,
    ];
    let stdin = match reservation {
        super::IdleReservation::Running(socket) => Stdio::from(std::os::fd::OwnedFd::from(socket)),
        super::IdleReservation::Stopped(lock) => {
            args.push("--host-stopped");
            Stdio::from(lock.into_file())
        }
    };
    let reply = output_with_stdin(&args, stdin)?;
    match reply.as_slice() {
        b"" => Ok(true),
        b"busy\n" => Ok(false),
        _ => Err("Could not confirm whether the update was installed.".into()),
    }
}

/// GPUI's normal restart brings the new window to the front. For an inactive
/// Desktop, use the platform's background launch and wait for the old process
/// to finish its quit observers before the new one reads the workspace.
pub fn restart_in_background(
    path: &std::path::Path,
    client_only: bool,
) -> std::io::Result<std::process::ChildStdin> {
    use std::os::unix::process::CommandExt;
    // The write end belongs to the old app. EOF releases the launcher even if
    // the old process dies, without polling a PID that could be recycled.
    #[cfg(target_os = "macos")]
    let script = r#"read -r _; exec /usr/bin/open -g -n --env OX_DESKTOP_RELAUNCH_BACKGROUND=1 "$0" --args "$@""#;
    #[cfg(not(target_os = "macos"))]
    let script = r#"read -r _; export OX_DESKTOP_RELAUNCH_BACKGROUND=1; exec "$0" "$@""#;
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script]).arg(path);
    if client_only {
        command.arg("--client-only");
    }
    let mut child = command.process_group(0).stdin(Stdio::piped()).spawn()?;
    Ok(child.stdin.take().expect("requested piped stdin"))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn background_relaunch_waits_for_desktop_and_preserves_client_only() {
        let tmp = tempfile::tempdir().unwrap();
        let binary = tmp.path().join("OX Desktop with spaces");
        let result = tmp.path().join("open");
        crate::executable::write(
            &binary,
            r#"#!/bin/sh
test "$OX_DESKTOP_RELAUNCH_BACKGROUND" = 1 && test "$1" = --client-only || exit 1
touch "${0%/*}/open"
"#,
        );
        let hold = restart_in_background(&binary, true).unwrap();
        assert!(!result.exists());
        drop(hold);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !result.exists() {
            assert!(
                std::time::Instant::now() < until,
                "replacement never launched"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}
