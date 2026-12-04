use ox_host_service::{Paths, ensure_running};
use std::{
    fs,
    io::{Read, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    process::Command,
};

const STOP: &[u8; 12] = b"fixture-stop";

#[test]
fn ensure_in_child() {
    if std::env::var_os("OX_TEST_SERVICE_CHILD").is_some() {
        ensure_running(&Paths::discover().unwrap()).unwrap();
    }
}

#[test]
fn serve_in_child() {
    let Some(socket) = std::env::var_os("OX_TEST_SERVICE_FIXTURE_SOCKET") else {
        return;
    };
    let socket = PathBuf::from(socket);
    let fixture_dir = PathBuf::from(std::env::var_os("OX_TEST_SERVICE_FIXTURE_DIR").unwrap());
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(fixture_dir.join("starts"))
        .unwrap()
        .write_all(b"start\n")
        .unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
    for stream in listener.incoming() {
        let mut input = [0; STOP.len()];
        if stream.unwrap().read_exact(&mut input).is_ok() && input == *STOP {
            break;
        }
    }
    fs::remove_file(socket).unwrap();
}

#[test]
fn simultaneous_desktops_start_one_daemon_that_survives_their_exit() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime/host.sock");
    let executable = dir.path().join("ox-host");
    fs::write(
        &executable,
        r#"#!/bin/sh
exec >> "$OX_TEST_SERVICE_FIXTURE_DIR/daemon.log" 2>&1
test "$1" = run && test "$2" = --socket || exit 2
export OX_TEST_SERVICE_FIXTURE_SOCKET="$3"
exec "$OX_TEST_SERVICE_EXE" --exact serve_in_child --nocapture
"#,
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let attempts: Vec<_> = (0..8)
        .map(|_| {
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "ensure_in_child"])
                .env("OX_TEST_SERVICE_CHILD", "1")
                .env("OX_TEST_SERVICE_EXE", std::env::current_exe().unwrap())
                .env("OX_TEST_SERVICE_FIXTURE_DIR", dir.path())
                .env("HOME", dir.path())
                .env("XDG_CONFIG_HOME", dir.path().join("config"))
                .env("OX_HOST_SOCKET", &socket)
                .env("OX_HOST_STATE_DIR", dir.path().join("state"))
                .env("PATH", dir.path())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let outputs: Vec<_> = attempts
        .into_iter()
        .map(|child| child.wait_with_output().unwrap())
        .collect();
    let daemon_result = UnixStream::connect(&socket).and_then(|mut daemon| daemon.write_all(STOP));
    for output in outputs {
        assert!(
            output.status.success(),
            "startup child exited with {}\n{}{}\ndaemon output:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            fs::read_to_string(dir.path().join("daemon.log")).unwrap_or_default(),
        );
    }
    daemon_result.unwrap();
    assert_eq!(
        fs::read_to_string(dir.path().join("starts")).unwrap(),
        "start\n"
    );
}
