//! End-to-end CLI tests for `ox host ssh` using fake `ssh` and `ox-host`
//! scripts created via `tests/common/executable.rs`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "common/executable.rs"]
mod executable;

fn ox_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ox")
}

const IROH_KEY: &str = "5f0b2a6c7d8e9f001122334455667788990011223344556677889900aabbccdd";
const PAIR_SECRET: &str = "secret-one-time-pair-code-9911";

fn write_fake_ssh_and_local_host(bin_dir: &Path, remote_home: &Path, capture_dir: &Path) {
    // Fake `ssh` records its exact argv and executes the remote command inside `REMOTE_HOME`
    // with a minimal `/usr/bin:/bin` PATH (verifying that the bootstrap script adds
    // `$HOME/.local/bin` itself and quotes every parameter safely for POSIX `/bin/sh`).
    executable::write(
        &bin_dir.join("ssh"),
        r#"#!/bin/sh
set -eu
printf '%s\n' "$@" > "$CAPTURE/ssh-argv"
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--" ]; then
    shift
    break
  fi
  shift
done
target="$1"
shift
printf '%s' "$target" > "$CAPTURE/ssh-target"
remote_cmd="$*"
HOME="$REMOTE_HOME" PATH="/usr/bin:/bin" exec /bin/sh -c "$remote_cmd"
"#,
    );

    // Local `ox-host` companion verifies `redeem --stdin --json [--link-host]` and confirms
    // that the invitation secret arrives exclusively over stdin (never in argv or env).
    executable::write(
        &bin_dir.join("ox-host"),
        r#"#!/bin/sh
set -eu
printf '%s\n' "$@" > "$CAPTURE/local-ox-host-argv"
env > "$CAPTURE/local-ox-host-env"
IFS= read -r invite
printf '%s' "$invite" > "$CAPTURE/local-ox-host-stdin"
link_host=false
for arg in "$@"; do
  if [ "$arg" = "--link-host" ]; then
    link_host=true
  fi
done
printf '{"id":"0123abcd-0123-4abc-8def-0123456789ab","name":"paired-from-host","origin":"iroh://%s","device_paired":true,"host_linked":%s}\n' "$FAKE_IROH_KEY" "$link_host"
"#,
    );

    let _ = (remote_home, capture_dir);
}

fn write_fake_remote_installer(path: &Path) {
    executable::write(
        path,
        &format!(
            r#"#!/bin/sh
set -eu
printf '%s\n' "$@" > "$CAPTURE/remote-installer-argv"
printf '%s' "${{OX_INSTALL_BASE_URL:-}}" > "$CAPTURE/remote-installer-base-url"
mkdir -p "$HOME/.local/bin"

cat > "$HOME/.local/bin/ox-host" <<'EOF'
#!/bin/sh
echo "ox-host 0.1.0-fixture"
EOF
chmod 755 "$HOME/.local/bin/ox-host"

cat > "$HOME/.local/bin/ox" <<'EOF'
#!/bin/sh
set -eu
state="$HOME/.ox-remote-fixture"
mkdir -p "$state"
if [ "${{1:-}}" = "host" ]; then
  shift
  sub="${{1:-}}"
  shift || true
  case "$sub" in
    status)
      if [ -f "$state/running" ]; then
        echo "OX host: running"
      else
        echo "OX host: stopped"
      fi
      ;;
    install)
      touch "$state/running"
      echo "Installed remote login service"
      ;;
    name)
      if [ "$#" -gt 0 ]; then
        printf '%s' "$1" > "$state/name"
      fi
      if [ -f "$state/name" ]; then
        cat "$state/name"
        printf '\n'
      else
        echo "remote-default-box"
      fi
      ;;
    pair)
      printf '%s\n' "$@" > "$CAPTURE/remote-pair-argv"
      printf '██▀▀██\n\nInvitation  ox://{IROH_KEY}/#pair={PAIR_SECRET}\nAddress     ox://{IROH_KEY}\nCode        ABCD-1234-EFGH\n'
      ;;
    *)
      echo "unexpected remote ox host subcommand: $sub" >&2
      exit 1
      ;;
  esac
  exit 0
fi
echo "ox 0.1.0-fixture"
EOF
chmod 755 "$HOME/.local/bin/ox"
"#
        ),
    );
}

fn run_ox(
    bin_dir: &Path,
    local_home: &Path,
    remote_home: &Path,
    capture_dir: &Path,
    extra_env: &[(&str, &str)],
    args: &[&str],
) -> std::process::Output {
    let mut cmd = Command::new(ox_bin());
    cmd.env_clear()
        .env("HOME", local_home)
        .env("CODEX_HOME", local_home.join(".codex"))
        .env("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()))
        .env("REMOTE_HOME", remote_home)
        .env("CAPTURE", capture_dir)
        .env("FAKE_IROH_KEY", IROH_KEY);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.args(args).output().expect("run ox")
}

#[test]
fn rejects_ssh_option_injection_and_respects_dry_run_without_spawning_ssh() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("bin");
    let local_home = tmp.path().join("local");
    let remote_home = tmp.path().join("remote");
    let capture = tmp.path().join("capture");
    for d in [&bin, &local_home, &remote_home, &capture] {
        fs::create_dir_all(d).unwrap();
    }
    write_fake_ssh_and_local_host(&bin, &remote_home, &capture);

    for bad in [
        &["host", "ssh", "-oProxyCommand=touch /tmp/pwn"][..],
        &["host", "ssh", "-Jevil@attacker.invalid"][..],
        &["host", "ssh", "--", "-oProxyCommand=evil"][..],
        &["host", "ssh", "ubuntu@host", "--port", "99999"][..],
        &["host", "ssh", "ubuntu@host", "--dev", "--stable"][..],
    ] {
        let out = run_ox(&bin, &local_home, &remote_home, &capture, &[], bad);
        assert!(
            !out.status.success(),
            "expected failure for {bad:?}, stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(
            !capture.join("ssh-argv").exists(),
            "ssh must never be spawned for rejected arguments {bad:?}"
        );
    }

    let dry = run_ox(
        &bin,
        &local_home,
        &remote_home,
        &capture,
        &[],
        &[
            "host",
            "ssh",
            "ubuntu@staging.example",
            "-p",
            "2222",
            "--worker-host",
            "--commands",
            "--name",
            "Staging Box",
            "--dry-run",
        ],
    );
    assert!(
        dry.status.success(),
        "dry-run failed: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let stdout = String::from_utf8_lossy(&dry.stdout);
    assert!(
        stdout.contains("Dry run: ox host ssh ubuntu@staging.example"),
        "{stdout}"
    );
    assert!(
        stdout.contains("ssh -p 2222 -- ubuntu@staging.example"),
        "{stdout}"
    );
    assert!(
        stdout.contains("ox host pair --worker-host --commands"),
        "{stdout}"
    );
    assert!(!capture.join("ssh-argv").exists());
    assert!(!capture.join("local-ox-host-argv").exists());
}

#[test]
fn bootstraps_missing_remote_ox_safely_escapes_name_and_redeems_via_stdin() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("bin");
    let local_home = tmp.path().join("local");
    let remote_home = tmp.path().join("remote");
    let capture = tmp.path().join("capture");
    for d in [&bin, &local_home, &remote_home, &capture] {
        fs::create_dir_all(d).unwrap();
    }
    write_fake_ssh_and_local_host(&bin, &remote_home, &capture);
    let installer = tmp.path().join("fake-install.sh");
    write_fake_remote_installer(&installer);
    let install_url = format!("file://{}", installer.display());

    // First verify --no-install fails clearly when remote lacks ox/ox-host.
    let refused = run_ox(
        &bin,
        &local_home,
        &remote_home,
        &capture,
        &[],
        &["host", "ssh", "ubuntu@gpu.example", "--no-install"],
    );
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("--no-install"), "{stderr}");
    assert!(!capture.join("local-ox-host-argv").exists());

    // Now run full zero-preinstall bootstrap with hostile shell metacharacters in --name.
    let tricky_name = "Oscar's \"GPU\" $(touch /tmp/ox-injected) `echo PWNED`";
    let pwn_probe = PathBuf::from("/tmp/ox-injected");
    let _ = fs::remove_file(&pwn_probe);

    let out = run_ox(
        &bin,
        &local_home,
        &remote_home,
        &capture,
        &[
            ("OX_INSTALL_BASE_URL", "https://mirror.example.com/ox/dev"),
            ("OX_ALLOW_UNSIGNED", "1"),
        ],
        &[
            "host",
            "ssh",
            "ubuntu@gpu.example",
            "-p",
            "2202",
            "--name",
            tricky_name,
            "--worker-host",
            "--commands",
            "--terminal",
            "--dev",
            "--install-url",
            &install_url,
        ],
    );
    assert!(
        out.status.success(),
        "bootstrap failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !pwn_probe.exists(),
        "shell metacharacters in --name were executed!"
    );

    // Check exact ssh arguments: `-p 2202 -- ubuntu@gpu.example sh -c '...'`
    let ssh_argv: Vec<String> = fs::read_to_string(capture.join("ssh-argv"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        &ssh_argv[..4],
        &["-p", "2202", "--", "ubuntu@gpu.example"],
        "{ssh_argv:?}"
    );
    assert!(!ssh_argv.join("\n").contains(PAIR_SECRET));

    // Check installer flags and base URL forwarded to remote install.sh.
    let installer_argv = fs::read_to_string(capture.join("remote-installer-argv")).unwrap();
    assert_eq!(
        installer_argv.lines().collect::<Vec<_>>(),
        vec!["--host", "--dev", "--allow-unsigned"]
    );
    assert_eq!(
        fs::read_to_string(capture.join("remote-installer-base-url")).unwrap(),
        "https://mirror.example.com/ox/dev"
    );

    // Check remote host name stored verbatim with zero shell expansion.
    let stored_name = fs::read_to_string(remote_home.join(".ox-remote-fixture/name")).unwrap();
    assert_eq!(stored_name, tricky_name);

    // Check remote `ox host pair` flags.
    let pair_argv = fs::read_to_string(capture.join("remote-pair-argv")).unwrap();
    assert_eq!(
        pair_argv.lines().collect::<Vec<_>>(),
        vec!["--terminal", "--worker-host", "--commands"]
    );

    // Check local redemption: secret arrived ONLY on stdin, NEVER in argv or env.
    let local_argv = fs::read_to_string(capture.join("local-ox-host-argv")).unwrap();
    assert_eq!(
        local_argv.lines().collect::<Vec<_>>(),
        vec!["redeem", "--stdin", "--json", "--link-host"]
    );
    assert!(!local_argv.contains(PAIR_SECRET));
    let local_env = fs::read_to_string(capture.join("local-ox-host-env")).unwrap();
    assert!(!local_env.contains(PAIR_SECRET));
    let local_stdin = fs::read_to_string(capture.join("local-ox-host-stdin")).unwrap();
    assert_eq!(local_stdin, format!("ox://{IROH_KEY}/#pair={PAIR_SECRET}"));

    // Check printed summary.
    let summary = String::from_utf8_lossy(&out.stdout);
    assert!(summary.contains(tricky_name), "{summary}");
    assert!(summary.contains("iroh://5f0b2a6c7d8e9f00…"), "{summary}");
    assert!(
        summary.contains("device, terminal, worker-host, commands"),
        "{summary}"
    );
    assert!(summary.contains("ox worker hosts"), "{summary}");
    assert!(
        !summary.contains(PAIR_SECRET),
        "summary must not print pairing secret"
    );

    // Second run with `--no-install` now succeeds because `ox` and `ox-host` are installed in `$REMOTE_HOME/.local/bin`.
    fs::remove_file(capture.join("remote-installer-argv")).unwrap();
    let second = run_ox(
        &bin,
        &local_home,
        &remote_home,
        &capture,
        &[],
        &["host", "ssh", "ubuntu@gpu.example", "--no-install"],
    );
    assert!(
        second.status.success(),
        "second run with --no-install failed: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(
        !capture.join("remote-installer-argv").exists(),
        "installer must not run when ox and ox-host are already installed"
    );
}
