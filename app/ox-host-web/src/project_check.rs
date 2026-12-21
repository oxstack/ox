//! An opt-in, isolated check of a receiver-owned Git snapshot.
use crate::server::App;
use serde_json::{Value, json};
use std::{fs::File, io, path::Path};
#[cfg(target_os = "linux")]
use std::{
    io::Seek,
    process::{Command, Stdio},
};

pub(crate) use crate::devices::ProjectCheck as Rule;

pub(crate) fn available() -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::sync::OnceLock;
        static PROBE: OnceLock<()> = OnceLock::new();
        if PROBE.get().is_some() {
            return true;
        }
        let available = sandbox()
            .args(["--", "/usr/bin/python3", "-V"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if available {
            let _ = PROBE.set(());
        }
        available
    }
    #[cfg(not(target_os = "linux"))]
    false
}

const RUNTIME_MOUNTS: &[&str] = &[
    "/usr/bin",
    "/usr/lib",
    "/usr/lib64",
    "/bin",
    "/lib",
    "/lib64",
];

fn overlaps_runtime(path: &Path) -> bool {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    RUNTIME_MOUNTS.iter().any(|mount| {
        let mount = Path::new(mount)
            .canonicalize()
            .unwrap_or_else(|_| Path::new(mount).to_owned());
        path.starts_with(&mount) || mount.starts_with(&path)
    })
}

#[cfg(target_os = "linux")]
fn sandbox() -> Command {
    let mut command = Command::new("/usr/bin/bwrap");
    command.env_clear().args([
        "--unshare-all",
        "--unshare-user",
        "--disable-userns",
        "--assert-userns-disabled",
        "--cap-drop",
        "ALL",
        "--new-session",
        "--die-with-parent",
    ]);
    for mount in RUNTIME_MOUNTS {
        command.args(["--ro-bind-try", mount, mount]);
    }
    command.args([
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--dir",
        "/home",
        "--tmpfs",
        "/tmp",
        "--tmpfs",
        "/workspace",
        "--chdir",
        "/workspace",
        "--clearenv",
        "--setenv",
        "HOME",
        "/tmp",
        "--setenv",
        "PATH",
        "/usr/bin:/bin",
        "--setenv",
        "PYTHONDONTWRITEBYTECODE",
        "1",
    ]);
    command
}

pub(crate) async fn projects(app: &App, host: &str) -> io::Result<Vec<Rule>> {
    if !tokio::task::spawn_blocking(available)
        .await
        .map_err(io::Error::other)?
    {
        return Ok(vec![]);
    }
    let private = app.state.lock().unwrap().worker_directory();
    if overlaps_runtime(&private)
        || std::env::var_os("HOME").is_some_and(|home| overlaps_runtime(Path::new(&home)))
    {
        return Ok(vec![]);
    }
    let paths = crate::inventory::projects(app, host).await?;
    tokio::task::spawn_blocking(move || {
        let private = private.canonicalize().unwrap_or(private);
        let mut projects: Vec<_> = paths
            .iter()
            .filter_map(|path| {
                let path = path.canonicalize().ok()?;
                if path.starts_with(&private)
                    || overlaps_runtime(&path)
                    || !path.join(".git").exists()
                {
                    return None;
                }
                let label = path.file_name()?.to_str()?.to_owned();
                if label.chars().any(char::is_control) {
                    return None;
                }
                Some(Rule {
                    project: path,
                    label,
                })
            })
            .collect();
        projects.sort_by(|a, b| {
            a.label
                .cmp(&b.label)
                .then_with(|| a.project.cmp(&b.project))
        });
        projects.dedup();
        Ok(projects)
    })
    .await
    .map_err(io::Error::other)?
}

#[cfg(target_os = "linux")]
fn test_snapshot(project: &Path) -> io::Result<Value> {
    // Transfer only committed files. The sandbox gets the archive as stdin
    // and has no checkout, Git metadata, home directory or host sockets.
    let git = || {
        let mut command = Command::new("/usr/bin/git");
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_NO_LAZY_FETCH", "1")
            .args(["-c", "protocol.allow=never"])
            .arg("-C")
            .arg(project)
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        command
    };
    let revision = git()
        .args(["rev-parse", "--verify", "HEAD^{commit}"])
        .output()?;
    let commit = String::from_utf8_lossy(&revision.stdout);
    let commit = commit.trim();
    if !revision.status.success()
        || !matches!(commit.len(), 40 | 64)
        || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Ok(json!({"status":"snapshot_unavailable"}));
    }
    let mut archive = tempfile::tempfile()?;
    let created = git()
        .args(["archive", "--format=tar", commit])
        .stdout(archive.try_clone()?)
        .status()?;
    if !created.success() {
        return Ok(json!({"status":"snapshot_unavailable","commit":commit}));
    }
    archive.rewind()?;
    const CHECK: &str = r#"
        /usr/bin/tar -xf - || exit 4
        exec /usr/bin/python3 -c '
import sys
import unittest
suite = unittest.defaultTestLoader.discover(".")
sys.exit(3 if not suite.countTestCases() else not unittest.TextTestRunner().run(suite).wasSuccessful())
'
"#;
    let checked = sandbox()
        .args(["--", "/usr/bin/sh", "-c", CHECK])
        .stdin(archive)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    let status = match checked.code() {
        Some(0) => "passed",
        Some(3) => "no_tests",
        Some(4) => "snapshot_unavailable",
        _ => "failed",
    };
    Ok(json!({"status":status,"commit":commit}))
}

#[cfg(not(target_os = "linux"))]
fn test_snapshot(_: &Path) -> io::Result<Value> {
    Err(io::ErrorKind::Unsupported.into())
}

pub(crate) fn run(
    state_dir: &Path,
    source: &str,
    id: uuid::Uuid,
    rule: &Rule,
) -> io::Result<Value> {
    if !available() || overlaps_runtime(state_dir) || overlaps_runtime(&rule.project) {
        return Ok(json!({"status":"isolation_unavailable"}));
    }
    let source = uuid::Uuid::parse_str(source).map_err(io::Error::other)?;
    let receipts = state_dir.join("project-check-receipts");
    crate::state::private_dir(&receipts)?;
    let name = format!("{source}-{id}.json");
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(receipts.join(format!("{source}-{id}.lock")))?;
    match lock.try_lock() {
        Ok(()) => (),
        Err(std::fs::TryLockError::WouldBlock) => return Ok(json!({"status":"running"})),
        Err(std::fs::TryLockError::Error(error)) => return Err(error),
    }
    let result = run_locked(&receipts, &name, rule);
    let _ = lock.unlock();
    result
}

fn run_locked(receipts: &Path, name: &str, rule: &Rule) -> io::Result<Value> {
    match File::open(receipts.join(name)) {
        Ok(file) => {
            let mut saved: Value = serde_json::from_reader(file)?;
            if saved["status"] == "started" {
                saved["status"] = "outcome_unknown".into();
            }
            return Ok(saved);
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    crate::state::write_registry(receipts, name, &json!({"status":"started"}))?;
    // Only status and the checked revision cross the host link. A test may
    // print source text, so the runner discards stdout and stderr.
    let result = test_snapshot(&rule.project)?;
    crate::state::write_registry(receipts, name, &result)?;
    Ok(result)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    #[test]
    fn sandbox_has_no_home_network_or_repository_metadata_for_a_committed_test() {
        if !available() {
            // Hosts without working bubblewrap advertise no approved checks.
            assert!(
                run(
                    Path::new("/unused"),
                    "",
                    uuid::Uuid::nil(),
                    &Rule {
                        project: "/unused".into(),
                        label: "test".into(),
                    }
                )
                .unwrap()["status"]
                    == "isolation_unavailable"
            );
            return;
        }
        let fixture = tempfile::tempdir().unwrap();
        let project = fixture.path().join("repo");
        std::fs::create_dir(&project).unwrap();
        let secret = fixture.path().join("secret.txt");
        std::fs::write(&secret, "host private fixture").unwrap();
        let network = std::fs::read_link("/proc/self/ns/net").unwrap();
        let test = format!(
            r#"
import os, pathlib, socket, unittest
class Isolation(unittest.TestCase):
    def test_boundary(self):
        self.assertEqual(os.getcwd(), "/workspace")
        self.assertFalse(pathlib.Path({secret:?}).exists())
        self.assertEqual(list(pathlib.Path("/home").iterdir()), [])
        self.assertNotIn("SSH_AUTH_SOCK", os.environ)
        self.assertNotEqual(os.readlink("/proc/self/ns/net"), {network:?})
        self.assertFalse(pathlib.Path(".git").exists())
        self.assertFalse(pathlib.Path("untracked.txt").exists())
        with self.assertRaises(OSError):
            socket.create_connection(("192.0.2.1", 80), timeout=1)
"#,
            secret = secret.to_str().unwrap(),
            network = network.to_str().unwrap()
        );
        std::fs::write(project.join("test_boundary.py"), test).unwrap();
        let git = |args: &[&str]| {
            assert!(
                Command::new("/usr/bin/git")
                    .current_dir(&project)
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .args(args)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .unwrap()
                    .success()
            );
        };
        git(&["init"]);
        git(&["add", "test_boundary.py"]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-m",
            "fixture",
        ]);
        std::fs::write(project.join("untracked.txt"), "untracked").unwrap();
        let result = test_snapshot(&project).unwrap();
        assert_eq!(result["status"], "passed");
        assert!(matches!(result["commit"].as_str().unwrap().len(), 40 | 64));
        assert!(secret.is_file());
    }
}
