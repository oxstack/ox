//! The listener receives no OX control socket or user's environment.

use crate::provider::RelayError;
use std::path::Path;
use tokio::process::Command;

pub(super) fn command(port: u16, isolated: bool) -> Result<Command, RelayError> {
    let executable = std::env::current_exe()?.canonicalize()?;
    let (mut command, executable) = if isolated {
        platform(&executable)?
    } else {
        let mut command = Command::new(&executable);
        command.env_clear();
        (command, executable)
    };
    if isolated {
        command.arg(executable);
    }
    command
        .args(["routine", "github-webhook", "__listener"])
        .arg(port.to_string())
        .current_dir("/");
    Ok(command)
}

#[cfg(target_os = "linux")]
fn platform(executable: &Path) -> Result<(Command, std::path::PathBuf), RelayError> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or("The webhook sandbox requires a systemd user session.")?;
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or("Cannot locate the webhook sandbox's home mount.")?;
    let target = home.join("ox-webhook-bin");
    let operand = |path: &Path| -> Result<String, RelayError> {
        let value = path
            .to_str()
            .ok_or("The webhook sandbox requires UTF-8 paths.")?;
        if value.contains([':', '%', '\\', '"']) || value.chars().any(char::is_whitespace) {
            return Err("The webhook sandbox cannot mount that executable path.".into());
        }
        Ok(value.into())
    };
    let mut command = Command::new("/usr/bin/systemd-run");
    command
        .args([
            "--user",
            "--quiet",
            "--wait",
            "--pipe",
            "--collect",
            "--service-type=exec",
            "--property=ProtectHome=tmpfs",
            "--property=ProtectSystem=strict",
            "--property=PrivateTmp=yes",
            "--property=NoNewPrivileges=yes",
            "--property=InaccessiblePaths=/proc",
            "--property=RestrictAddressFamilies=AF_INET",
            "--property=SystemCallFilter=~connect io_uring_setup",
            "--property=SystemCallErrorNumber=EPERM",
        ])
        .arg(format!(
            "--property=TemporaryFileSystem={}:ro",
            operand(&runtime)?
        ))
        .arg(format!(
            "--property=BindReadOnlyPaths={}:{}",
            operand(executable)?,
            operand(&target)?
        ))
        .args(["/usr/bin/env", "-i"]);
    Ok((command, target))
}

#[cfg(target_os = "macos")]
const PROFILE: &str = r#"
(version 1)
(deny default)
(allow process-exec (literal (param "OX_EXECUTABLE")))
(allow file-read-metadata)
; The runtime opens its working directory before executing main.
(allow file-read* (literal "/") (literal (param "OX_EXECUTABLE")) (subpath "/System/Library") (subpath "/usr/lib"))
(allow sysctl-read)
(allow system-socket (socket-domain AF_INET))
(allow network-bind (local ip "localhost:*"))
(allow network-inbound (local ip "localhost:*"))
"#;

#[cfg(target_os = "macos")]
fn platform(executable: &Path) -> Result<(Command, std::path::PathBuf), RelayError> {
    let mut command = Command::new("/usr/bin/sandbox-exec");
    let mut parameter = std::ffi::OsString::from("OX_EXECUTABLE=");
    parameter.push(executable);
    command
        .env_clear()
        .current_dir("/")
        .arg("-D")
        .arg(parameter)
        .args(["-p", PROFILE]);
    Ok((command, executable.to_path_buf()))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn platform(_: &Path) -> Result<(Command, std::path::PathBuf), RelayError> {
    Err("The GitHub webhook sandbox requires Linux or macOS.".into())
}

#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::{Ipv4Addr, TcpStream},
        process::Stdio,
        sync::mpsc,
        time::Duration,
    };

    #[test]
    fn seatbelt_allows_serving_loopback_and_hides_user_credentials() {
        let secret = tempfile::NamedTempFile::new().unwrap();
        let executable = std::env::current_exe().unwrap().canonicalize().unwrap();
        let (command, executable) = platform(&executable).unwrap();
        let mut command = command.into_std();
        let mut child = command
            .arg(executable)
            .args([
                "--exact",
                "routine_cli::github::sandbox::macos_tests::seatbelt_test_child",
                "--nocapture",
            ])
            .env("OX_WEBHOOK_TEST_SECRET", secret.path())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (sender, receiver) = mpsc::channel();
        let stdout = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(port) = line.strip_prefix("port=") {
                    let _ = sender.send(port.parse::<u16>().unwrap());
                } else {
                    eprintln!("Seatbelt test child: {line}");
                }
            }
        });
        let port = receiver.recv_timeout(Duration::from_secs(10));
        let result = port.and_then(|port| {
            TcpStream::connect((Ipv4Addr::LOCALHOST, port))
                .and_then(|mut stream| stream.write_all(b"ok"))
                .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        });
        if result.is_err() {
            let _ = child.kill();
        }
        let status = child.wait().unwrap();
        assert!(status.success(), "Seatbelt child exited with {status}");
        result.unwrap();
    }

    #[test]
    fn seatbelt_test_child() {
        let Some(secret) = std::env::var_os("OX_WEBHOOK_TEST_SECRET") else {
            return;
        };
        assert!(std::fs::read(secret).is_err());
        use tokio::io::AsyncReadExt;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                    .await
                    .unwrap();
                let port = listener.local_addr().unwrap().port();
                assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err());
                println!("port={port}");
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut message = [0; 2];
                stream.read_exact(&mut message).await.unwrap();
                assert_eq!(&message, b"ok");
            });
    }
}
