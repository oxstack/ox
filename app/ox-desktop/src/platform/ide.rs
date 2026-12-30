//! External IDE `:line:col` and paired remote-host SSH URI openers.
//!
//! Never invokes a shell (`sh -c`). Local invocations pass validated absolute
//! path arguments directly to the editor executable via `Command::new`, and
//! remote paired-host invocations build RFC-3986 percent-encoded `zed://`,
//! `vscode://`, or `cursor://` URIs (or POSIX single-quoted `ssh -t -- <host>`
//! arguments for Neovim in a terminal).
use gpui::App;
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExternalEditor {
    #[default]
    OsDefault,
    Zed,
    VsCode,
    Cursor,
    NeovimTerminal,
    RustRover,
    Xcode,
}

impl ExternalEditor {
    pub(crate) fn choices() -> &'static [Self] {
        #[cfg(target_os = "macos")]
        {
            &[
                Self::OsDefault,
                Self::Zed,
                Self::VsCode,
                Self::Cursor,
                Self::NeovimTerminal,
                Self::RustRover,
                Self::Xcode,
            ]
        }
        #[cfg(not(target_os = "macos"))]
        {
            &[
                Self::OsDefault,
                Self::Zed,
                Self::VsCode,
                Self::Cursor,
                Self::NeovimTerminal,
                Self::RustRover,
            ]
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::OsDefault => "OS Default",
            Self::Zed => "Zed",
            Self::VsCode => "VS Code",
            Self::Cursor => "Cursor",
            Self::NeovimTerminal => "Neovim (terminal)",
            Self::RustRover => "RustRover",
            Self::Xcode => "Xcode",
        }
    }

    pub(crate) const fn short_label(self) -> &'static str {
        match self {
            Self::OsDefault => "OS Default",
            Self::Zed => "Zed",
            Self::VsCode => "VS Code",
            Self::Cursor => "Cursor",
            Self::NeovimTerminal => "Neovim",
            Self::RustRover => "RustRover",
            Self::Xcode => "Xcode",
        }
    }

    pub(crate) const fn supports_remote_ssh(self) -> bool {
        matches!(
            self,
            Self::Zed | Self::VsCode | Self::Cursor | Self::NeovimTerminal
        )
    }

    pub(crate) fn open_button_label(self, is_remote_ssh: bool) -> String {
        if is_remote_ssh {
            format!("Open in {} (SSH)", self.short_label())
        } else if self == Self::OsDefault {
            "Open on host".into()
        } else {
            format!("Open in {}", self.short_label())
        }
    }
}

/// Validate a `~/.ssh/config` host alias or `user@hostname` mapping.
/// Rejects leading `-`, path/query separators, `..`, whitespace, and control characters
/// so neither URI authority confusion nor `ssh` option flag injection is possible.
pub(crate) fn validate_ssh_host(raw: &str) -> Result<&str, &'static str> {
    let host = raw.trim();
    if host.is_empty() {
        return Err("Enter an SSH host alias (for example devbox or ubuntu@10.0.0.5).");
    }
    if host.len() > 253 {
        return Err("SSH host alias must be at most 253 characters.");
    }
    if host.starts_with('-') {
        return Err("SSH host alias cannot start with '-'.");
    }
    if host.contains("..") {
        return Err("SSH host alias cannot contain '..'.");
    }
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'@'))
    {
        return Err("Use only letters, numbers, '.', '-', '_', or '@' in the SSH host alias.");
    }
    Ok(host)
}

fn validate_local_path(path: &Path) -> Result<String, &'static str> {
    use std::path::Component;

    if !path.is_absolute() {
        return Err("File path must be absolute.");
    }
    let Some(text) = path.to_str() else {
        return Err("File path is not valid UTF-8.");
    };
    if text.is_empty() || text.starts_with('-') || text.chars().any(char::is_control) {
        return Err("File path contains invalid control characters.");
    }
    let mut prefix: Option<&OsStr> = None;
    let mut stack: Vec<&OsStr> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => {
                prefix = Some(p.as_os_str());
                stack.clear();
            }
            Component::RootDir => stack.clear(),
            Component::CurDir => {}
            Component::Normal(seg) => stack.push(seg),
            Component::ParentDir => {
                if stack.pop().is_none() {
                    return Err("File path cannot traverse above root.");
                }
            }
        }
    }
    let mut clean = PathBuf::new();
    if let Some(p) = prefix {
        clean.push(p);
    }
    clean.push(Path::new("/"));
    for seg in stack {
        clean.push(seg);
    }
    clean
        .to_str()
        .map(str::to_owned)
        .ok_or("File path is not valid UTF-8.")
}

/// Normalize and validate an absolute Unix path for remote SSH editor invocation,
/// rejecting relative paths, control characters, and any `..` traversal above `/`.
pub(crate) fn normalize_remote_unix_path(path: &Path) -> Result<String, &'static str> {
    let Some(text) = path.to_str() else {
        return Err("Remote file path is not valid UTF-8.");
    };
    if !text.starts_with('/') || text.chars().any(char::is_control) {
        return Err("Remote file path must be an absolute Unix path starting with '/'.");
    }
    let mut stack: Vec<&str> = Vec::new();
    for seg in text.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if stack.pop().is_none() {
                    return Err("Remote file path cannot traverse above '/'.");
                }
            }
            normal => stack.push(normal),
        }
    }
    let mut normalized = String::with_capacity(text.len().max(1));
    if stack.is_empty() {
        normalized.push('/');
    } else {
        for seg in stack {
            normalized.push('/');
            normalized.push_str(seg);
        }
    }
    Ok(normalized)
}

/// Resolve a review file path (`rel_or_abs`) against `workspace_root`, normalizing `.`
/// and `..` lexically while rejecting any `..` traversal that escapes `workspace_root`
/// (for relative paths or `..`-bearing absolute paths) or escapes `/`.
pub(crate) fn resolve_workspace_target_path(
    workspace_root: &Path,
    rel_or_abs: &str,
) -> Result<PathBuf, &'static str> {
    use std::path::Component;

    if !workspace_root.is_absolute() {
        return Err("Workspace root must be an absolute path.");
    }
    if rel_or_abs.is_empty() || rel_or_abs.chars().any(char::is_control) {
        return Err("Review file path is empty or contains invalid control characters.");
    }

    let mut base_prefix: Option<std::ffi::OsString> = None;
    let mut base_stack: Vec<std::ffi::OsString> = Vec::new();
    for comp in workspace_root.components() {
        match comp {
            Component::Prefix(p) => {
                base_prefix = Some(p.as_os_str().to_owned());
                base_stack.clear();
            }
            Component::RootDir => base_stack.clear(),
            Component::CurDir => {}
            Component::Normal(seg) => base_stack.push(seg.to_owned()),
            Component::ParentDir => {
                if base_stack.pop().is_none() {
                    return Err("Workspace root cannot traverse above '/'.");
                }
            }
        }
    }
    let build_abs = |prefix: Option<&std::ffi::OsString>, segs: &[std::ffi::OsString]| -> PathBuf {
        let mut out = PathBuf::new();
        if let Some(p) = prefix {
            out.push(p);
        }
        out.push(Path::new("/"));
        for seg in segs {
            out.push(seg);
        }
        out
    };
    let normalized_base = build_abs(base_prefix.as_ref(), &base_stack);

    let candidate = Path::new(rel_or_abs);
    if candidate.is_absolute() {
        let mut prefix: Option<std::ffi::OsString> = None;
        let mut stack: Vec<std::ffi::OsString> = Vec::new();
        let mut saw_parent_dir = false;
        for comp in candidate.components() {
            match comp {
                Component::Prefix(p) => {
                    prefix = Some(p.as_os_str().to_owned());
                    stack.clear();
                }
                Component::RootDir => stack.clear(),
                Component::CurDir => {}
                Component::Normal(seg) => stack.push(seg.to_owned()),
                Component::ParentDir => {
                    saw_parent_dir = true;
                    if stack.pop().is_none() {
                        return Err("File path cannot traverse above '/'.");
                    }
                }
            }
        }
        let resolved = build_abs(prefix.as_ref(), &stack);
        if saw_parent_dir && !resolved.starts_with(&normalized_base) {
            return Err("File path cannot traverse outside the workspace root.");
        }
        Ok(resolved)
    } else {
        let mut rel_stack: Vec<std::ffi::OsString> = Vec::new();
        for comp in candidate.components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(seg) => rel_stack.push(seg.to_owned()),
                Component::ParentDir => {
                    if rel_stack.pop().is_none() {
                        return Err("File path cannot traverse outside the workspace root.");
                    }
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err("File path contains an invalid root component.");
                }
            }
        }
        let mut combined = base_stack;
        combined.extend(rel_stack);
        Ok(build_abs(base_prefix.as_ref(), &combined))
    }
}

fn verify_remote_ssh_uri_target(
    editor: ExternalEditor,
    expected_host: &str,
    uri: &str,
) -> Result<(), &'static str> {
    let (expected_prefix, expected_target) = match editor {
        ExternalEditor::Zed => ("zed://ssh/", expected_host.to_owned()),
        ExternalEditor::VsCode => (
            "vscode://vscode-remote/",
            format!("ssh-remote+{expected_host}"),
        ),
        ExternalEditor::Cursor => (
            "cursor://vscode-remote/",
            format!("ssh-remote+{expected_host}"),
        ),
        _ => return Err("This editor does not support remote SSH URIs."),
    };
    let Some(after_authority) = uri.strip_prefix(expected_prefix) else {
        return Err("Composed SSH URI authority did not match expected scheme.");
    };
    let Some((target_seg, rest_path)) = after_authority.split_once('/') else {
        return Err("Composed SSH URI is missing a root path separator.");
    };
    if target_seg != expected_target {
        return Err("Composed SSH URI target did not match configured SSH host.");
    }
    let path_without_loc = rest_path
        .rsplit_once(':')
        .and_then(|(p, _)| p.rsplit_once(':'))
        .map_or(rest_path, |(p, _)| p);
    for seg in path_without_loc.split('/') {
        let lower = seg.to_ascii_lowercase();
        if seg == "."
            || seg == ".."
            || lower == "%2e"
            || lower == "%2e%2e"
            || lower == ".%2e"
            || lower == "%2e."
        {
            return Err("Composed SSH URI cannot contain dot-segment traversal.");
        }
    }
    Ok(())
}

/// Percent-encode each segment of an absolute Unix path while keeping `/` separators.
pub(crate) fn encode_uri_path(path: &str) -> String {
    let mut encoded = String::with_capacity(path.len() + 16);
    for segment in path.split('/') {
        if segment.is_empty() {
            continue;
        }
        encoded.push('/');
        for &byte in segment.as_bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
                encoded.push(byte as char);
            } else {
                use std::fmt::Write as _;
                let _ = write!(encoded, "%{byte:02X}");
            }
        }
    }
    if encoded.is_empty() {
        encoded.push('/');
    }
    encoded
}

/// Build the remote SSH editor URI for Zed, VS Code, or Cursor at exact `:line:col`.
pub(crate) fn remote_ssh_uri(
    editor: ExternalEditor,
    ssh_host: &str,
    remote_path: &Path,
    line: Option<usize>,
    col: Option<usize>,
) -> Result<String, &'static str> {
    let host = validate_ssh_host(ssh_host)?;
    let normalized_path = normalize_remote_unix_path(remote_path)?;
    let encoded_path = encode_uri_path(&normalized_path);
    let line = line.unwrap_or(1).max(1);
    let col = col.unwrap_or(1).max(1);
    let uri = match editor {
        ExternalEditor::Zed => format!("zed://ssh/{host}{encoded_path}:{line}:{col}"),
        ExternalEditor::VsCode => {
            format!("vscode://vscode-remote/ssh-remote+{host}{encoded_path}:{line}:{col}")
        }
        ExternalEditor::Cursor => {
            format!("cursor://vscode-remote/ssh-remote+{host}{encoded_path}:{line}:{col}")
        }
        _ => return Err("This editor does not support remote SSH URIs."),
    };
    verify_remote_ssh_uri_target(editor, host, &uri)?;
    Ok(uri)
}

/// Escape an arbitrary string as a single literal POSIX single-quoted token.
fn posix_single_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Build the remote SSH Neovim command argument passed after `ssh -t -- <host>`.
fn remote_neovim_command(
    remote_path: &Path,
    line: Option<usize>,
    col: Option<usize>,
) -> Result<String, &'static str> {
    let normalized_path = normalize_remote_unix_path(remote_path)?;
    let line = line.unwrap_or(1).max(1);
    let col = col.unwrap_or(1).max(1);
    Ok(format!(
        "nvim '+call cursor({line},{col})' -- {}",
        posix_single_quote(&normalized_path)
    ))
}

fn spawn_detached(exe: &Path, args: &[String], search_path: &OsStr) -> io::Result<()> {
    let mut child = Command::new(exe)
        .args(args)
        .env("PATH", search_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn find_editor_binary(
    candidates: &[&str],
    macos_app_bins: &[&str],
    search_path: &OsStr,
) -> Option<PathBuf> {
    for name in candidates {
        if let Some(found) = super::find(name, search_path) {
            return Some(found);
        }
    }
    #[cfg(target_os = "macos")]
    for candidate in macos_app_bins {
        let path = Path::new(candidate);
        if super::executable(path) {
            return Some(path.to_path_buf());
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = macos_app_bins;
    None
}

fn spawn_in_terminal(inner_argv: &[String], search_path: &OsStr) -> Result<(), String> {
    if let Ok(term_env) = std::env::var("TERMINAL") {
        let trimmed = term_env.trim();
        if !trimmed.is_empty()
            && !trimmed.contains(char::is_whitespace)
            && !trimmed.starts_with('-')
            && let Some(exe) = super::find(trimmed, search_path)
        {
            let name = exe.file_name().and_then(|n| n.to_str()).unwrap_or(trimmed);
            let args = terminal_args_for(name, inner_argv);
            spawn_detached(&exe, &args, search_path).map_err(|e| e.to_string())?;
            return Ok(());
        }
    }
    for candidate in [
        "xdg-terminal-exec",
        "ghostty",
        "alacritty",
        "kitty",
        "foot",
        "wezterm",
    ] {
        if let Some(exe) = super::find(candidate, search_path) {
            let args = terminal_args_for(candidate, inner_argv);
            spawn_detached(&exe, &args, search_path).map_err(|e| e.to_string())?;
            return Ok(());
        }
    }
    Err("No supported terminal emulator (ghostty, alacritty, kitty, foot, wezterm) was found on PATH.".into())
}

fn terminal_args_for(terminal_name: &str, inner_argv: &[String]) -> Vec<String> {
    let mut args = Vec::with_capacity(inner_argv.len() + 2);
    match terminal_name {
        "wezterm" => {
            args.push("start".into());
            args.push("--".into());
        }
        "kitty" | "foot" | "xdg-terminal-exec" => {}
        _ => {
            args.push("-e".into());
        }
    }
    args.extend_from_slice(inner_argv);
    args
}

/// Open a local file at `:line:col` in `editor`.
pub(crate) fn open_local(
    editor: ExternalEditor,
    path: &Path,
    line: Option<usize>,
    col: Option<usize>,
    cx: &mut App,
) -> Result<(), String> {
    let validated = validate_local_path(path).map_err(str::to_owned)?;
    let line_no = line.unwrap_or(1).max(1);
    let col_no = col.unwrap_or(1).max(1);
    let search_path = super::child_path();

    match editor {
        ExternalEditor::OsDefault => {
            cx.open_with_system(Path::new(&validated));
            Ok(())
        }
        ExternalEditor::Zed => {
            let target = format!("{validated}:{line_no}:{col_no}");
            if let Some(exe) = find_editor_binary(
                &["zed", "zeditor"],
                &["/Applications/Zed.app/Contents/MacOS/cli"],
                &search_path,
            ) {
                spawn_detached(&exe, &[target], &search_path).map_err(|e| e.to_string())
            } else {
                let encoded = encode_uri_path(&validated);
                cx.open_url(&format!("zed://file{encoded}:{line_no}:{col_no}"));
                Ok(())
            }
        }
        ExternalEditor::VsCode => {
            let target = format!("{validated}:{line_no}:{col_no}");
            if let Some(exe) = find_editor_binary(
                &["code"],
                &["/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code"],
                &search_path,
            ) {
                spawn_detached(&exe, &["--goto".into(), target], &search_path)
                    .map_err(|e| e.to_string())
            } else {
                let encoded = encode_uri_path(&validated);
                cx.open_url(&format!("vscode://file{encoded}:{line_no}:{col_no}"));
                Ok(())
            }
        }
        ExternalEditor::Cursor => {
            let target = format!("{validated}:{line_no}:{col_no}");
            if let Some(exe) = find_editor_binary(
                &["cursor"],
                &["/Applications/Cursor.app/Contents/Resources/app/bin/cursor"],
                &search_path,
            ) {
                spawn_detached(&exe, &["--goto".into(), target], &search_path)
                    .map_err(|e| e.to_string())
            } else {
                let encoded = encode_uri_path(&validated);
                cx.open_url(&format!("cursor://file{encoded}:{line_no}:{col_no}"));
                Ok(())
            }
        }
        ExternalEditor::NeovimTerminal => {
            let Some(nvim) = super::find("nvim", &search_path) else {
                return Err("Could not find 'nvim' on PATH.".into());
            };
            let argv = vec![
                nvim.to_string_lossy().into_owned(),
                format!("+call cursor({line_no},{col_no})"),
                "--".into(),
                validated,
            ];
            spawn_in_terminal(&argv, &search_path)
        }
        ExternalEditor::RustRover => {
            if let Some(exe) = find_editor_binary(
                &["rustrover"],
                &["/Applications/RustRover.app/Contents/MacOS/rustrover"],
                &search_path,
            ) {
                spawn_detached(
                    &exe,
                    &[
                        "--line".into(),
                        line_no.to_string(),
                        "--column".into(),
                        col_no.to_string(),
                        validated,
                    ],
                    &search_path,
                )
                .map_err(|e| e.to_string())
            } else {
                Err("Could not find 'rustrover' on PATH.".into())
            }
        }
        ExternalEditor::Xcode => {
            if let Some(exe) = find_editor_binary(&["xed"], &["/usr/bin/xed"], &search_path) {
                spawn_detached(
                    &exe,
                    &["--line".into(), line_no.to_string(), validated],
                    &search_path,
                )
                .map_err(|e| e.to_string())
            } else {
                Err("Could not find Xcode's 'xed' launcher.".into())
            }
        }
    }
}

/// Open a remote file on a paired host using its configured SSH host alias.
pub(crate) fn open_remote_ssh(
    editor: ExternalEditor,
    ssh_host: &str,
    remote_path: &Path,
    line: Option<usize>,
    col: Option<usize>,
    cx: &mut App,
) -> Result<(), String> {
    if editor == ExternalEditor::NeovimTerminal {
        let host = validate_ssh_host(ssh_host).map_err(str::to_owned)?;
        let remote_cmd = remote_neovim_command(remote_path, line, col).map_err(str::to_owned)?;
        let search_path = super::child_path();
        let Some(ssh) = super::find("ssh", &search_path) else {
            return Err("Could not find 'ssh' on PATH.".into());
        };
        let argv = vec![
            ssh.to_string_lossy().into_owned(),
            "-t".into(),
            "--".into(),
            host.to_owned(),
            remote_cmd,
        ];
        return spawn_in_terminal(&argv, &search_path);
    }
    let uri = remote_ssh_uri(editor, ssh_host, remote_path, line, col).map_err(str::to_owned)?;
    cx.open_url(&uri);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_exact_zed_and_vscode_remote_ssh_uris_with_percent_encoding() {
        assert_eq!(
            remote_ssh_uri(
                ExternalEditor::Zed,
                "devbox",
                Path::new("/home/oscar/work/src/engine.rs"),
                Some(42),
                Some(9),
            )
            .unwrap(),
            "zed://ssh/devbox/home/oscar/work/src/engine.rs:42:9"
        );
        assert_eq!(
            remote_ssh_uri(
                ExternalEditor::VsCode,
                "ubuntu@10.0.0.5",
                Path::new("/srv/my repo/file#1?.rs"),
                Some(12),
                None,
            )
            .unwrap(),
            "vscode://vscode-remote/ssh-remote+ubuntu@10.0.0.5/srv/my%20repo/file%231%3F.rs:12:1"
        );
        assert_eq!(
            remote_ssh_uri(
                ExternalEditor::Cursor,
                "gpu-node_1",
                Path::new("/workspace/main.py"),
                None,
                None,
            )
            .unwrap(),
            "cursor://vscode-remote/ssh-remote+gpu-node_1/workspace/main.py:1:1"
        );
    }

    #[test]
    fn rejects_flag_and_uri_injection_in_ssh_hosts_and_paths() {
        assert!(validate_ssh_host("-oProxyCommand=sh").is_err());
        assert!(validate_ssh_host("host/../../etc").is_err());
        assert!(validate_ssh_host("host?foo=bar").is_err());
        assert!(validate_ssh_host("host name").is_err());
        assert!(validate_ssh_host("prod..host").is_err());
        assert_eq!(
            validate_ssh_host("  dev-host.internal  ").unwrap(),
            "dev-host.internal"
        );

        assert!(validate_local_path(Path::new("relative/file.rs")).is_err());
        assert!(validate_local_path(Path::new("/tmp/bad\nline.rs")).is_err());
        assert!(normalize_remote_unix_path(Path::new("relative.rs")).is_err());
        assert!(normalize_remote_unix_path(Path::new("/srv/bad\0null.rs")).is_err());
    }

    #[test]
    fn blocks_dot_segment_traversal_and_preserves_configured_ssh_target() {
        // Adversarial absolute paths that try to pop above `/` into the SSH host segment.
        for escaping_abs in [
            "/../attacker-host/pwn.rs",
            "/workspace/../../attacker-host/pwn.rs",
            "/home/oscar/../../../ssh-remote+evil/pwn.rs",
            "/a/b/c/../../../../etc/passwd",
        ] {
            for editor in [
                ExternalEditor::Zed,
                ExternalEditor::VsCode,
                ExternalEditor::Cursor,
            ] {
                assert!(
                    remote_ssh_uri(editor, "devbox", Path::new(escaping_abs), Some(1), Some(1))
                        .is_err(),
                    "must reject escaping path {escaping_abs} for {editor:?}"
                );
            }
            assert!(remote_neovim_command(Path::new(escaping_abs), Some(1), Some(1)).is_err());
            assert!(validate_local_path(Path::new(escaping_abs)).is_err());
        }

        // Adversarial relative and `..`-bearing absolute paths resolved against workspace root.
        let root = Path::new("/home/oscar/work/sub");
        for escaping_review_path in [
            "../sibling.rs",
            "src/../../sibling.rs",
            "../../../../attacker-host/pwn.rs",
            "/home/oscar/work/sub/../sibling.rs",
            "/home/oscar/work/sub/../../../../../attacker-host/pwn.rs",
        ] {
            assert!(
                resolve_workspace_target_path(root, escaping_review_path).is_err(),
                "must reject workspace escape {escaping_review_path}"
            );
        }

        // Non-escaping internal `..` segments normalize cleanly without emitting any `..` into the URI.
        let in_root =
            resolve_workspace_target_path(root, "pkg/../src/./lib.rs").expect("in-workspace path");
        assert_eq!(in_root, PathBuf::from("/home/oscar/work/sub/src/lib.rs"));

        let zed_uri = remote_ssh_uri(
            ExternalEditor::Zed,
            "devbox",
            Path::new("/home/oscar/work/pkg/../src/./lib.rs"),
            Some(10),
            Some(2),
        )
        .unwrap();
        assert_eq!(zed_uri, "zed://ssh/devbox/home/oscar/work/src/lib.rs:10:2");
        assert!(!zed_uri.contains(".."));

        let vscode_uri = remote_ssh_uri(
            ExternalEditor::VsCode,
            "ubuntu@10.0.0.5",
            Path::new("/srv/app/dir/../main.rs"),
            Some(3),
            Some(1),
        )
        .unwrap();
        assert_eq!(
            vscode_uri,
            "vscode://vscode-remote/ssh-remote+ubuntu@10.0.0.5/srv/app/main.rs:3:1"
        );
    }

    #[test]
    fn escapes_remote_neovim_paths_inside_single_quotes() {
        let cmd = remote_neovim_command(
            Path::new("/tmp/evil'; touch /tmp/pwned; '.rs"),
            Some(7),
            Some(3),
        )
        .unwrap();
        assert_eq!(
            cmd,
            "nvim '+call cursor(7,3)' -- '/tmp/evil'\\''; touch /tmp/pwned; '\\''.rs'"
        );
    }
}
