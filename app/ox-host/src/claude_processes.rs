//! Whether a Claude Code session still has a process, whoever started it.

use ox_desk_core::claude::live::argv_names;

/// Whether any running `claude` process names the native session `id` on its
/// command line, OX's own headless clients included, such as one that outlived
/// an engine killed during its turn. `None` when the processes cannot be listed.
/// Uses /proc on Linux and `ps` elsewhere.
pub(crate) fn named(id: &str) -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        let entries = std::fs::read_dir("/proc").ok()?;
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !name.as_encoded_bytes().iter().all(u8::is_ascii_digit) {
                continue;
            }
            if let Ok(raw) = std::fs::read(entry.path().join("cmdline")) {
                let args: Vec<&str> = raw
                    .split(|b| *b == 0)
                    .filter_map(|a| std::str::from_utf8(a).ok())
                    .filter(|a| !a.is_empty())
                    .collect();
                if argv_names(&args, id) {
                    return Some(true);
                }
            }
        }
        Some(false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let output = std::process::Command::new("ps")
            .args(["-axww", "-o", "command="])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let listing = String::from_utf8_lossy(&output.stdout);
        Some(listing.lines().any(|line| {
            let args: Vec<&str> = line.split_whitespace().collect();
            argv_names(&args, id)
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_headless_claude_process_names_its_session() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude");
        std::fs::write(&claude, "#!/bin/sh\nread line\n").unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        let id = "21234567-abcd-4567-abcd-0123456789ab";
        assert_eq!(named(id), Some(false));
        let mut child = std::process::Command::new("/bin/sh")
            .arg(&claude)
            .args(["-p", "--output-format", "stream-json", "--resume", id])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // The shell waits on its input with this argv until it is stopped.
        let seen = (0..50).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            named(id) == Some(true)
        });
        let _ = child.kill();
        let _ = child.wait();
        assert!(seen);
    }
}
