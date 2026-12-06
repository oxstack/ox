//! Bounded, read-only workspace file preview for paired remote clients.
//!
//! Reads are strictly confined to a known project directory and its linked Git
//! worktrees, after canonicalization, and never expose OX secret files or
//! special filesystem nodes (FIFOs, sockets, devices).
use ox_desk_core::{file_links::percent_decode_utf8, host_protocol::WorkspaceFile};
use std::{
    fs::{self, File},
    io::Read as _,
    path::{Path, PathBuf},
};

/// Maximum text bytes returned in one workspace preview.
pub(crate) const MAX_PREVIEW_BYTES: usize = 256 * 1024;
/// Maximum sorted directory entries returned in one directory preview.
const MAX_DIRECTORY_ENTRIES: usize = 200;

/// Read a bounded preview of `path` within `project` (or one of its linked Git
/// worktrees), excluding `state_dir` and OX secret files.
pub(crate) fn read(
    project: &Path,
    path: &Path,
    state_dir: &Path,
    codex_home: Option<&Path>,
) -> Result<WorkspaceFile, String> {
    if !project.is_absolute() {
        return Err("Workspace root must be an absolute path.".into());
    }
    let canonical_project = fs::canonicalize(project)
        .map_err(|_| "This project folder is no longer available on the host.".to_owned())?;
    let candidate = resolve_candidate(&canonical_project, path)?;
    let canonical = fs::canonicalize(&candidate)
        .map_err(|_| "File not found in this workspace on the host.".to_owned())?;

    if !within_workspace(&canonical_project, &canonical) {
        return Err(
            "This path is outside the thread's workspace and cannot be previewed remotely. Copy the path to open it on the host."
                .into(),
        );
    }
    if is_protected_ox_secret(&canonical, state_dir, codex_home) {
        return Err("OX credential and host state files cannot be read remotely.".into());
    }

    let meta = fs::metadata(&canonical)
        .map_err(|e| format!("Could not inspect this workspace path: {e}"))?;
    if meta.is_dir() {
        return read_directory(&canonical);
    }
    if !meta.is_file() {
        return Err("Only regular files and folders can be previewed.".into());
    }

    let file =
        File::open(&canonical).map_err(|e| format!("Could not open this workspace file: {e}"))?;
    let opened_meta = file
        .metadata()
        .map_err(|e| format!("Could not inspect this workspace file: {e}"))?;
    if !opened_meta.is_file() {
        return Err("Only regular files and folders can be previewed.".into());
    }
    let total_bytes = opened_meta.len();

    let mut buf = Vec::with_capacity((total_bytes as usize).min(MAX_PREVIEW_BYTES + 1));
    let mut handle = file.take((MAX_PREVIEW_BYTES + 1) as u64);
    handle
        .read_to_end(&mut buf)
        .map_err(|e| format!("Could not read this workspace file: {e}"))?;

    let truncated = buf.len() > MAX_PREVIEW_BYTES;
    if truncated {
        buf.truncate(MAX_PREVIEW_BYTES);
    }

    if buf.contains(&0) {
        return Ok(WorkspaceFile {
            path: canonical,
            content: None,
            truncated: false,
            total_bytes,
            is_directory: false,
            is_binary: true,
        });
    }

    let text = match String::from_utf8(buf) {
        Ok(text) => text,
        Err(err) if truncated => {
            // A multi-byte UTF-8 character may have been split at MAX_PREVIEW_BYTES.
            let valid_up_to = err.utf8_error().valid_up_to();
            let trailing = err.as_bytes().len().saturating_sub(valid_up_to);
            if trailing < 4 && err.utf8_error().error_len().is_none() {
                let mut bytes = err.into_bytes();
                bytes.truncate(valid_up_to);
                String::from_utf8(bytes).expect("prefix up to valid_up_to is valid UTF-8")
            } else {
                return Ok(WorkspaceFile {
                    path: canonical,
                    content: None,
                    truncated: false,
                    total_bytes,
                    is_directory: false,
                    is_binary: true,
                });
            }
        }
        Err(_) => {
            return Ok(WorkspaceFile {
                path: canonical,
                content: None,
                truncated: false,
                total_bytes,
                is_directory: false,
                is_binary: true,
            });
        }
    };

    Ok(WorkspaceFile {
        path: canonical,
        content: Some(text),
        truncated,
        total_bytes,
        is_directory: false,
        is_binary: false,
    })
}

fn resolve_candidate(canonical_project: &Path, requested: &Path) -> Result<PathBuf, String> {
    if requested.as_os_str().is_empty() {
        return Err("File path is empty.".into());
    }
    let join = |p: &Path| {
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            canonical_project.join(p)
        }
    };
    let primary = join(requested);
    if primary.exists() {
        return Ok(primary);
    }
    if let Some(raw) = requested.to_str()
        && raw.contains('%')
        && let Some(decoded) = percent_decode_utf8(raw)
        && !decoded.contains('\0')
    {
        let fallback = join(Path::new(&decoded));
        if fallback.exists() {
            return Ok(fallback);
        }
    }
    Ok(primary)
}

fn read_directory(dir: &Path) -> Result<WorkspaceFile, String> {
    let entries =
        fs::read_dir(dir).map_err(|e| format!("Could not read this workspace folder: {e}"))?;
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let mut name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            name.push('/');
        }
        names.push(name);
    }
    names.sort_unstable();
    let total = names.len() as u64;
    let truncated = names.len() > MAX_DIRECTORY_ENTRIES;
    names.truncate(MAX_DIRECTORY_ENTRIES);
    Ok(WorkspaceFile {
        path: dir.to_path_buf(),
        content: Some(names.join("\n")),
        truncated,
        total_bytes: total,
        is_directory: true,
        is_binary: false,
    })
}

fn within_workspace(canonical_project: &Path, canonical_target: &Path) -> bool {
    if canonical_target.starts_with(canonical_project) {
        return true;
    }
    git_worktree_roots(canonical_project)
        .into_iter()
        .any(|root| canonical_target.starts_with(&root))
}

/// Pure-Rust discovery of the main checkout and linked Git worktrees sharing
/// `canonical_project`'s common Git directory (no subprocesses spawned).
fn git_worktree_roots(canonical_project: &Path) -> Vec<PathBuf> {
    let Some(common_dir) = find_git_common_dir(canonical_project) else {
        return Vec::new();
    };
    let mut roots = Vec::new();
    if common_dir.file_name().and_then(|n| n.to_str()) == Some(".git")
        && let Some(main_root) = common_dir.parent()
        && let Ok(canon) = fs::canonicalize(main_root)
    {
        roots.push(canon);
    }
    let worktrees_dir = common_dir.join("worktrees");
    if let Ok(entries) = fs::read_dir(&worktrees_dir) {
        for entry in entries.flatten() {
            let gitdir_file = entry.path().join("gitdir");
            let Ok(raw) = fs::read_to_string(&gitdir_file) else {
                continue;
            };
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let dot_git = PathBuf::from(trimmed);
            let resolved_dot_git = if dot_git.is_absolute() {
                dot_git
            } else {
                entry.path().join(dot_git)
            };
            if let Some(worktree_root) = resolved_dot_git.parent()
                && let Ok(canon) = fs::canonicalize(worktree_root)
                && !roots.contains(&canon)
            {
                roots.push(canon);
            }
        }
    }
    roots
}

fn find_git_common_dir(start: &Path) -> Option<PathBuf> {
    for dir in start.ancestors() {
        let dot_git = dir.join(".git");
        let Ok(meta) = fs::symlink_metadata(&dot_git) else {
            continue;
        };
        if meta.is_dir() {
            return fs::canonicalize(&dot_git).ok();
        }
        if meta.is_file() {
            let content = fs::read_to_string(&dot_git).ok()?;
            let gitdir_raw = content.trim().strip_prefix("gitdir:")?.trim();
            let gitdir = if Path::new(gitdir_raw).is_absolute() {
                PathBuf::from(gitdir_raw)
            } else {
                dir.join(gitdir_raw)
            };
            let gitdir = fs::canonicalize(gitdir).ok()?;
            let commondir_file = gitdir.join("commondir");
            if let Ok(common_raw) = fs::read_to_string(&commondir_file) {
                let common_raw = common_raw.trim();
                let common = if Path::new(common_raw).is_absolute() {
                    PathBuf::from(common_raw)
                } else {
                    gitdir.join(common_raw)
                };
                return fs::canonicalize(common).ok();
            }
            return Some(gitdir);
        }
    }
    None
}

fn is_protected_ox_secret(
    canonical_target: &Path,
    state_dir: &Path,
    codex_home: Option<&Path>,
) -> bool {
    if let Ok(canon_state) = fs::canonicalize(state_dir)
        && canonical_target.starts_with(&canon_state)
    {
        return true;
    }
    if let Some(codex_home) = codex_home
        && let Ok(canon_codex) = fs::canonicalize(codex_home)
        && canonical_target.starts_with(&canon_codex)
        && matches!(
            canonical_target.file_name().and_then(|n| n.to_str()),
            Some("ox-api-keys.json" | "auth.json")
        )
    {
        return true;
    }
    matches!(
        canonical_target.file_name().and_then(|n| n.to_str()),
        Some("ox-api-keys.json" | "iroh-key.json" | "relay.json")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    #[test]
    fn reads_text_and_directory_inside_project() {
        let root = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        let docs = root.path().join("docs");
        fs::create_dir_all(&docs).unwrap();
        let plan = docs.join("routines.md");
        fs::write(&plan, "# Routines\nHello\n").unwrap();

        let file = read(root.path(), &plan, state.path(), None).unwrap();
        assert_eq!(file.content.as_deref(), Some("# Routines\nHello\n"));
        assert!(!file.truncated);
        assert!(!file.is_binary);
        assert!(!file.is_directory);

        let rel = read(
            root.path(),
            Path::new("docs/routines.md"),
            state.path(),
            None,
        )
        .unwrap();
        assert_eq!(rel.path, file.path);

        let dir = read(root.path(), &docs, state.path(), None).unwrap();
        assert!(dir.is_directory);
        assert_eq!(dir.content.as_deref(), Some("routines.md"));
    }

    #[test]
    fn rejects_traversal_symlink_escape_and_ox_secrets() {
        let root = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let state = root.path().join(".ox-state");
        let codex = root.path().join(".codex");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&codex).unwrap();

        let outside_file = outside.path().join("secret.txt");
        fs::write(&outside_file, "top secret").unwrap();
        let escape_link = root.path().join("escape.txt");
        symlink(&outside_file, &escape_link).unwrap();

        assert!(read(root.path(), &outside_file, &state, Some(&codex)).is_err());
        assert!(read(root.path(), &escape_link, &state, Some(&codex)).is_err());

        let host_key = state.join("iroh-key.json");
        fs::write(&host_key, "{}").unwrap();
        assert!(read(root.path(), &host_key, &state, Some(&codex)).is_err());

        let api_keys = codex.join("ox-api-keys.json");
        fs::write(&api_keys, "{}").unwrap();
        assert!(read(root.path(), &api_keys, &state, Some(&codex)).is_err());
    }

    #[test]
    fn reads_files_in_linked_git_worktree() {
        let base = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        let main_repo = base.path().join("main");
        let linked_wt = base.path().join("wt-483");
        let wt_meta = main_repo.join(".git/worktrees/wt-483");
        fs::create_dir_all(&wt_meta).unwrap();
        fs::create_dir_all(&linked_wt).unwrap();

        let wt_dot_git = linked_wt.join(".git");
        fs::write(&wt_dot_git, format!("gitdir: {}\n", wt_meta.display())).unwrap();
        fs::write(
            wt_meta.join("gitdir"),
            format!("{}\n", wt_dot_git.display()),
        )
        .unwrap();
        fs::write(wt_meta.join("commondir"), "../..\n").unwrap();

        let target = linked_wt.join("plan.md");
        fs::write(&target, "Worktree plan\n").unwrap();

        // Reading a file in the linked worktree from the main repo project succeeds.
        let from_main = read(&main_repo, &target, state.path(), None).unwrap();
        assert_eq!(from_main.content.as_deref(), Some("Worktree plan\n"));

        // And reading a file in the main repo from the linked worktree succeeds.
        let main_file = main_repo.join("README.md");
        fs::write(&main_file, "Main readme\n").unwrap();
        let from_wt = read(&linked_wt, &main_file, state.path(), None).unwrap();
        assert_eq!(from_wt.content.as_deref(), Some("Main readme\n"));
    }

    #[test]
    fn flags_binary_and_truncates_utf8_on_char_boundary() {
        let root = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        let bin = root.path().join("image.bin");
        fs::write(&bin, b"\x89PNG\r\n\x1a\n\0\0\0").unwrap();
        let got = read(root.path(), &bin, state.path(), None).unwrap();
        assert!(got.is_binary);
        assert!(got.content.is_none());

        let big = root.path().join("big.txt");
        // Place a 2-byte UTF-8 character across MAX_PREVIEW_BYTES.
        let mut data = vec![b'a'; MAX_PREVIEW_BYTES - 1];
        data.extend_from_slice("étail".as_bytes());
        fs::write(&big, &data).unwrap();
        let got = read(root.path(), &big, state.path(), None).unwrap();
        assert!(!got.is_binary);
        assert!(got.truncated);
        assert_eq!(got.content.as_ref().unwrap().len(), MAX_PREVIEW_BYTES - 1);
    }
}
