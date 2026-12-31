//! Bounded, read-only workspace file preview for paired remote clients.
//!
//! By default, reads are confined to a known project directory and its linked
//! Git worktrees after canonicalization. The host operator can lift the
//! workspace containment boundary with `[host] allow_outside_workspace_preview
//! = true` in `codeox.toml` or `OX_ALLOW_OUTSIDE_WORKSPACE_PREVIEW=1`. OX
//! credential/state files and special filesystem nodes (FIFOs, sockets,
//! devices) are never readable remotely.
use ox_desk_core::{
    file_links::percent_decode_utf8, host_protocol::WorkspaceFile,
    settings_protocol::workspace_preview,
};
use std::{
    collections::{BinaryHeap, HashSet, VecDeque},
    fs::{self, File},
    io::Read as _,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant, SystemTime},
};

/// Maximum text bytes returned in one workspace preview.
pub(crate) const MAX_PREVIEW_BYTES: usize = 256 * 1024;
/// Maximum sorted directory entries returned in one directory preview.
const MAX_DIRECTORY_ENTRIES: usize = 200;

/// Whether the host operator opted into previewing files outside the thread's
/// workspace (via `OX_ALLOW_OUTSIDE_WORKSPACE_PREVIEW=1` or `[host]
/// allow_outside_workspace_preview = true` in `codeox.toml`).
pub(crate) fn allow_outside_workspace(codex_home: Option<&Path>) -> bool {
    workspace_preview::environment_enabled() || allow_outside_in_config(codex_home)
}

fn allow_outside_in_config(codex_home: Option<&Path>) -> bool {
    let Some(dir) = codex_home else {
        return false;
    };
    let Ok(Some(doc)) = crate::worker_placement::read_document(&dir.join("codeox.toml")) else {
        return false;
    };
    doc.get("host")
        .and_then(|host| host.get(workspace_preview::KEY))
        .and_then(toml_edit::Item::as_bool)
        .unwrap_or(false)
}

#[derive(Default)]
pub(crate) struct PreviewOptions {
    pub(crate) allow_outside: bool,
    pub(crate) include_png: bool,
}

/// Read a bounded preview of `path` within `project` (or one of its linked Git
/// worktrees, or anywhere on the host when `allow_outside` is true), excluding
/// `state_dir` and OX secret files. When `literal_path` is supplied (for links
/// ending in `:digits`), the literal path is preferred whenever it exists on
/// the host.
pub(crate) fn read(
    project: &Path,
    path: &Path,
    literal_path: Option<&Path>,
    state_dir: &Path,
    codex_home: Option<&Path>,
    home: Option<&Path>,
    options: PreviewOptions,
) -> Result<WorkspaceFile, String> {
    if !project.is_absolute() {
        return Err("Workspace root must be an absolute path.".into());
    }
    let canonical_project = fs::canonicalize(project)
        .map_err(|_| "This project folder is no longer available on the host.".to_owned())?;

    let (canonical, matched_literal) = if let Some(literal) = literal_path
        && let Ok(literal_candidate) = resolve_candidate(&canonical_project, literal, home)
        && let Ok(literal_canonical) = fs::canonicalize(&literal_candidate)
    {
        (literal_canonical, true)
    } else {
        let candidate = resolve_candidate(&canonical_project, path, home)?;
        let canonical = fs::canonicalize(&candidate)
            .map_err(|_| "File not found in this workspace on the host.".to_owned())?;
        (canonical, false)
    };

    if is_protected_ox_secret(&canonical, state_dir, codex_home) {
        return Err("OX credential and host state files cannot be read remotely.".into());
    }
    let meta = fs::metadata(&canonical)
        .map_err(|e| format!("Could not inspect this workspace path: {e}"))?;
    if !meta.is_file() && !meta.is_dir() {
        return Err("Only regular files and folders can be previewed.".into());
    }
    if !options.allow_outside && !within_workspace(&canonical_project, &canonical) {
        return Err(workspace_preview::OUTSIDE_WORKSPACE_MESSAGE.into());
    }
    if meta.is_dir() {
        return read_directory(&canonical, matched_literal);
    }

    let mut file =
        File::open(&canonical).map_err(|e| format!("Could not open this workspace file: {e}"))?;
    let opened_meta = file
        .metadata()
        .map_err(|e| format!("Could not inspect this workspace file: {e}"))?;
    if !opened_meta.is_file() {
        return Err("Only regular files and folders can be previewed.".into());
    }
    let total_bytes = opened_meta.len();

    let mut buf = Vec::with_capacity((total_bytes as usize).min(MAX_PREVIEW_BYTES + 1));
    let mut handle = file.by_ref().take((MAX_PREVIEW_BYTES + 1) as u64);
    handle
        .read_to_end(&mut buf)
        .map_err(|e| format!("Could not read this workspace file: {e}"))?;

    let png = if options.include_png {
        ox_desk_core::host_protocol::WorkspacePng::read_after_prefix(&buf, file, total_bytes)
            .map_err(|e| format!("Could not read this workspace image: {e}"))?
    } else {
        None
    };
    let truncated = buf.len() > MAX_PREVIEW_BYTES;
    if truncated {
        buf.truncate(MAX_PREVIEW_BYTES);
    }

    if buf.contains(&0) {
        return Ok(WorkspaceFile {
            path: canonical,
            content: None,
            png,
            truncated: false,
            total_bytes,
            is_directory: false,
            is_binary: true,
            matched_literal,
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
                    png: None,
                    truncated: false,
                    total_bytes,
                    is_directory: false,
                    is_binary: true,
                    matched_literal,
                });
            }
        }
        Err(_) => {
            return Ok(WorkspaceFile {
                path: canonical,
                content: None,
                png: None,
                truncated: false,
                total_bytes,
                is_directory: false,
                is_binary: true,
                matched_literal,
            });
        }
    };

    Ok(WorkspaceFile {
        path: canonical,
        content: Some(text),
        png: None,
        truncated,
        total_bytes,
        is_directory: false,
        is_binary: false,
        matched_literal,
    })
}

fn resolve_candidate(
    canonical_project: &Path,
    requested: &Path,
    home: Option<&Path>,
) -> Result<PathBuf, String> {
    if requested.as_os_str().is_empty() {
        return Err("File path is empty.".into());
    }
    let join = |p: &Path| -> Result<PathBuf, String> {
        if let Ok(rest) = p.strip_prefix("~") {
            let home = home.ok_or_else(|| {
                "Home directory is not set on this host to expand a ~/ path.".to_owned()
            })?;
            return Ok(if rest.as_os_str().is_empty() {
                home.to_path_buf()
            } else {
                home.join(rest)
            });
        }
        Ok(if p.is_absolute() {
            p.to_path_buf()
        } else {
            canonical_project.join(p)
        })
    };
    let primary = join(requested)?;
    if primary.exists() {
        return Ok(primary);
    }
    if let Some(raw) = requested.to_str()
        && raw.contains('%')
        && let Some(decoded) = percent_decode_utf8(raw)
        && !decoded.contains('\0')
    {
        let fallback = join(Path::new(&decoded))?;
        if fallback.exists() {
            return Ok(fallback);
        }
    }
    Ok(primary)
}

fn read_directory(dir: &Path, matched_literal: bool) -> Result<WorkspaceFile, String> {
    let entries =
        fs::read_dir(dir).map_err(|e| format!("Could not read this workspace folder: {e}"))?;
    let mut top: BinaryHeap<String> = BinaryHeap::with_capacity(MAX_DIRECTORY_ENTRIES);
    let mut total: u64 = 0;
    for entry in entries.flatten() {
        total = total.saturating_add(1);
        let mut name = entry.file_name().to_string_lossy().into_owned();
        // Since `name + "/"` always sorts after `name`, any entry whose bare name
        // already sorts at or after the current maximum of a full bounded heap
        // cannot enter the preview set; skip `file_type()` for it too.
        if top.len() == MAX_DIRECTORY_ENTRIES
            && top.peek().is_some_and(|max| name.as_str() >= max.as_str())
        {
            continue;
        }
        if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            name.push('/');
        }
        if top.len() < MAX_DIRECTORY_ENTRIES {
            top.push(name);
        } else if top.peek().is_some_and(|max| name < *max) {
            top.pop();
            top.push(name);
        }
    }
    let truncated = total > MAX_DIRECTORY_ENTRIES as u64;
    let names = top.into_sorted_vec();
    Ok(WorkspaceFile {
        path: dir.to_path_buf(),
        content: Some(names.join("\n")),
        png: None,
        truncated,
        total_bytes: total,
        is_directory: true,
        is_binary: false,
        matched_literal,
    })
}

pub(crate) fn within_workspace(canonical_project: &Path, canonical_target: &Path) -> bool {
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

/// Check only `canonical_project/.git` (never walk up into ancestor directories
/// such as `$HOME` or `/tmp`) and require a `HEAD` file so empty `.git` folders
/// are never treated as repository roots.
fn find_git_common_dir(canonical_project: &Path) -> Option<PathBuf> {
    let dot_git = canonical_project.join(".git");
    let meta = fs::symlink_metadata(&dot_git).ok()?;
    if meta.is_dir() {
        let canon = fs::canonicalize(&dot_git).ok()?;
        return canon.join("HEAD").is_file().then_some(canon);
    }
    if meta.is_file() {
        let content = fs::read_to_string(&dot_git).ok()?;
        let gitdir_raw = content.trim().strip_prefix("gitdir:")?.trim();
        let gitdir = if Path::new(gitdir_raw).is_absolute() {
            PathBuf::from(gitdir_raw)
        } else {
            canonical_project.join(gitdir_raw)
        };
        let gitdir = fs::canonicalize(gitdir).ok()?;
        let commondir_file = gitdir.join("commondir");
        let common = if let Ok(common_raw) = fs::read_to_string(&commondir_file) {
            let common_raw = common_raw.trim();
            let path = if Path::new(common_raw).is_absolute() {
                PathBuf::from(common_raw)
            } else {
                gitdir.join(common_raw)
            };
            fs::canonicalize(path).ok()?
        } else {
            gitdir
        };
        return common.join("HEAD").is_file().then_some(common);
    }
    None
}

pub(crate) fn is_protected_ox_secret(
    canonical_target: &Path,
    state_dir: &Path,
    codex_home: Option<&Path>,
) -> bool {
    if !state_dir.as_os_str().is_empty() {
        if canonical_target.starts_with(state_dir) {
            return true;
        }
        if let Ok(canon_state) = fs::canonicalize(state_dir) {
            if canonical_target.starts_with(&canon_state) {
                return true;
            }
            if canon_state.ends_with(crate::rolling::absorb::SECONDARY)
                && let Some(host_root) = canon_state.ancestors().nth(2)
                && !host_root.as_os_str().is_empty()
                && canonical_target.starts_with(host_root)
            {
                return true;
            }
        }
        if state_dir.ends_with(crate::rolling::absorb::SECONDARY)
            && let Some(host_root) = state_dir.ancestors().nth(2)
            && !host_root.as_os_str().is_empty()
            && canonical_target.starts_with(host_root)
        {
            return true;
        }
    }
    if canonical_target
        .components()
        .any(|c| c.as_os_str() == "secrets-tmp")
    {
        return true;
    }
    if let Some(codex_home) = codex_home
        && !codex_home.as_os_str().is_empty()
    {
        let in_codex = canonical_target.starts_with(codex_home)
            || fs::canonicalize(codex_home)
                .is_ok_and(|canon_codex| canonical_target.starts_with(&canon_codex));
        if in_codex
            && matches!(
                canonical_target.file_name().and_then(|n| n.to_str()),
                Some("ox-api-keys.json" | "auth.json" | ".credentials.json")
            )
        {
            return true;
        }
    }
    matches!(
        canonical_target.file_name().and_then(|n| n.to_str()),
        Some(
            "ox-api-keys.json"
                | "auth.json"
                | ".credentials.json"
                | "iroh-key.json"
                | "relay.json"
                | "mobile-push-relay.json"
        )
    )
}

/// Maximum filesystem entries inspected during one host-side `@` file search.
const MAX_SEARCH_ENTRIES: usize = 20_000;
/// Maximum directory depth visited during one host-side `@` file search.
const MAX_SEARCH_DEPTH: usize = 32;
/// Maximum wall-clock time spent scanning the workspace for one `@` file search.
const MAX_SEARCH_DURATION: Duration = Duration::from_millis(250);
/// Maximum ranked matches returned for one `@` file search.
const MAX_SEARCH_RESULTS: usize = 50;

/// One ranked workspace file match returned by host-side `@` mention search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FuzzyMatch {
    pub(crate) root: PathBuf,
    pub(crate) path: PathBuf,
    pub(crate) file_name: String,
    pub(crate) indices: Vec<usize>,
    pub(crate) score: i64,
}

/// Search `project` for files matching `query`, returning relative paths in rank order.
pub(crate) fn fuzzy_search_paths(project: &Path, query: &str) -> Result<Vec<PathBuf>, String> {
    Ok(fuzzy_search(project, query)?
        .into_iter()
        .map(|item| item.path)
        .collect())
}

/// Bounded, safe host-side workspace file fuzzy search confined to `project`.
const FILE_INDEX_CACHE_TTL: Duration = Duration::from_secs(5);
const MAX_CACHED_PROJECTS: usize = 6;

struct IndexedFile {
    path: PathBuf,
    normalized: String,
    file_name: String,
    depth: usize,
}

struct CachedFileIndex {
    root: PathBuf,
    root_mtime: Option<SystemTime>,
    gitignore_mtime: Option<SystemTime>,
    built_at: Instant,
    last_used: Instant,
    files: Arc<[IndexedFile]>,
}

fn file_index_cache() -> &'static Mutex<Vec<CachedFileIndex>> {
    static CACHE: OnceLock<Mutex<Vec<CachedFileIndex>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

/// Drop expired workspace file indexes during idle host maintenance so large
/// repo listings do not remain pinned in RAM after their 5 s TTL passes.
pub(crate) fn prune_expired() -> usize {
    let Ok(mut cache) = file_index_cache().lock() else {
        return 0;
    };
    let now = Instant::now();
    let before = cache.len();
    cache.retain(|entry| now.saturating_duration_since(entry.built_at) < FILE_INDEX_CACHE_TTL);
    if cache.is_empty() && cache.capacity() > 4 {
        cache.shrink_to_fit();
    }
    before.saturating_sub(cache.len())
}

fn dir_stamp(canonical_project: &Path) -> (Option<SystemTime>, Option<SystemTime>) {
    let root_mtime = fs::metadata(canonical_project)
        .ok()
        .and_then(|m| m.modified().ok());
    let gitignore_mtime = fs::symlink_metadata(canonical_project.join(".gitignore"))
        .ok()
        .and_then(|m| m.modified().ok());
    (root_mtime, gitignore_mtime)
}

pub(crate) fn fuzzy_search(project: &Path, query: &str) -> Result<Vec<FuzzyMatch>, String> {
    if !project.is_absolute() {
        return Err("Workspace root must be an absolute path.".into());
    }
    let canonical_project = fs::canonicalize(project)
        .map_err(|_| "This project folder is no longer available on the host.".to_owned())?;
    if !canonical_project.is_dir() {
        return Err("This project folder is no longer available on the host.".to_owned());
    }
    let (root_mtime, gitignore_mtime) = dir_stamp(&canonical_project);
    let now = Instant::now();
    if let Ok(mut cache) = file_index_cache().lock()
        && let Some(entry) = cache.iter_mut().find(|e| e.root == canonical_project)
        && entry.root_mtime == root_mtime
        && entry.gitignore_mtime == gitignore_mtime
        && now.saturating_duration_since(entry.built_at) < FILE_INDEX_CACHE_TTL
    {
        entry.last_used = now;
        let files = Arc::clone(&entry.files);
        drop(cache);
        return Ok(score_indexed_files(&canonical_project, &files, query));
    }

    let (files, hit_deadline) =
        walk_workspace_files(&canonical_project, MAX_SEARCH_ENTRIES, MAX_SEARCH_DURATION);
    let files: Arc<[IndexedFile]> = Arc::from(files);
    if !hit_deadline && let Ok(mut cache) = file_index_cache().lock() {
        let built_at = Instant::now();
        if let Some(entry) = cache.iter_mut().find(|e| e.root == canonical_project) {
            entry.root_mtime = root_mtime;
            entry.gitignore_mtime = gitignore_mtime;
            entry.built_at = built_at;
            entry.last_used = built_at;
            entry.files = Arc::clone(&files);
        } else {
            if cache.len() >= MAX_CACHED_PROJECTS
                && let Some((evict_idx, _)) = cache
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, entry)| entry.last_used)
            {
                cache.swap_remove(evict_idx);
            }
            cache.push(CachedFileIndex {
                root: canonical_project.clone(),
                root_mtime,
                gitignore_mtime,
                built_at,
                last_used: built_at,
                files: Arc::clone(&files),
            });
        }
    }
    Ok(score_indexed_files(&canonical_project, &files, query))
}

#[cfg(test)]
fn fuzzy_search_with_limits(
    project: &Path,
    query: &str,
    max_entries: usize,
    max_duration: Duration,
) -> Result<Vec<FuzzyMatch>, String> {
    if !project.is_absolute() {
        return Err("Workspace root must be an absolute path.".into());
    }
    let canonical_project = fs::canonicalize(project)
        .map_err(|_| "This project folder is no longer available on the host.".to_owned())?;
    if !canonical_project.is_dir() {
        return Err("This project folder is no longer available on the host.".to_owned());
    }
    let (files, _) = walk_workspace_files(&canonical_project, max_entries, max_duration);
    Ok(score_indexed_files(&canonical_project, &files, query))
}

fn walk_workspace_files(
    canonical_project: &Path,
    max_entries: usize,
    max_duration: Duration,
) -> (Vec<IndexedFile>, bool) {
    let deadline = Instant::now() + max_duration;
    let mut hit_deadline = false;
    let mut visited_entries: usize = 0;
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
    seen_dirs.insert(canonical_project.to_path_buf());

    let root_rules = Arc::new(read_gitignore(canonical_project));
    let mut queue: VecDeque<(PathBuf, usize, Arc<Vec<IgnoreRule>>)> = VecDeque::new();
    queue.push_back((canonical_project.to_path_buf(), 0, root_rules));

    let mut files: Vec<IndexedFile> = Vec::new();

    'walk: while let Some((dir, depth, inherited_rules)) = queue.pop_front() {
        if visited_entries >= max_entries {
            break;
        }
        if Instant::now() >= deadline {
            hit_deadline = true;
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let remaining = max_entries.saturating_sub(visited_entries);
        if remaining == 0 {
            break;
        }
        if Instant::now() >= deadline {
            hit_deadline = true;
            break;
        }
        let mut dir_entries = Vec::new();
        for entry in entries.flatten() {
            if dir_entries.len() >= remaining {
                break;
            }
            if Instant::now() >= deadline {
                hit_deadline = true;
                break;
            }
            dir_entries.push(entry);
        }
        dir_entries.sort_by_key(|entry| entry.file_name());

        for entry in dir_entries {
            if visited_entries >= max_entries {
                break 'walk;
            }
            if Instant::now() >= deadline {
                hit_deadline = true;
                break 'walk;
            }
            visited_entries += 1;

            let name_os = entry.file_name();
            let Some(name) = name_os.to_str() else {
                continue;
            };
            let entry_path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };

            let (is_dir, is_file, canonical_target) = if ft.is_symlink() {
                let Ok(canon) = fs::canonicalize(&entry_path) else {
                    continue;
                };
                if !canon.starts_with(canonical_project) {
                    continue;
                }
                let Ok(meta) = fs::metadata(&canon) else {
                    continue;
                };
                (meta.is_dir(), meta.is_file(), Some(canon))
            } else {
                (ft.is_dir(), ft.is_file(), None)
            };

            if is_dir && should_skip_dir(name) {
                continue;
            }
            let Ok(relative) = entry_path.strip_prefix(canonical_project) else {
                continue;
            };
            if !relative
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            {
                continue;
            }
            let Some(rel_str) = relative.to_str() else {
                continue;
            };
            let normalized = if rel_str.contains('\\') {
                rel_str.replace('\\', "/")
            } else {
                rel_str.to_owned()
            };

            if is_ignored(&inherited_rules, &normalized, name, is_dir) {
                continue;
            }

            if is_dir {
                if depth < MAX_SEARCH_DEPTH {
                    // `dir` is already canonical and `!ft.is_symlink()` guarantees
                    // `entry_path` is canonical inside `canonical_project` without
                    // an extra `realpath` syscall.
                    let canon_dir = canonical_target.unwrap_or_else(|| entry_path.clone());
                    if seen_dirs.insert(canon_dir) {
                        let extra_rules = read_gitignore_in(&entry_path, &normalized);
                        let next_rules = if extra_rules.is_empty() {
                            Arc::clone(&inherited_rules)
                        } else {
                            let mut combined = (*inherited_rules).clone();
                            combined.extend(extra_rules);
                            Arc::new(combined)
                        };
                        queue.push_back((entry_path, depth + 1, next_rules));
                    }
                }
                continue;
            }

            if !is_file {
                continue;
            }
            if matches!(
                name,
                "ox-api-keys.json"
                    | "auth.json"
                    | ".credentials.json"
                    | "iroh-key.json"
                    | "relay.json"
                    | "mobile-push-relay.json"
            ) {
                continue;
            }

            files.push(IndexedFile {
                path: relative.to_path_buf(),
                normalized,
                file_name: name.to_owned(),
                depth,
            });
        }
    }

    (files, hit_deadline)
}

fn score_indexed_files(
    canonical_project: &Path,
    files: &[IndexedFile],
    query: &str,
) -> Vec<FuzzyMatch> {
    let query = query.trim();
    let query_chars: Vec<char> = query.chars().collect();
    let query_lower: Vec<char> = query_chars.iter().flat_map(|c| c.to_lowercase()).collect();
    let query_lower_str: String = query_lower.iter().collect();
    let query_lower_ascii = query_lower_str
        .is_ascii()
        .then_some(query_lower_str.as_bytes());

    let mut matches: Vec<FuzzyMatch> = Vec::new();
    for file in files {
        if query_lower.is_empty() {
            matches.push(FuzzyMatch {
                root: canonical_project.to_path_buf(),
                path: file.path.clone(),
                file_name: file.file_name.clone(),
                indices: Vec::new(),
                score: -(file.depth as i64 * 1000) - file.normalized.len() as i64,
            });
        } else if let Some((score, indices)) = fuzzy_score(
            &file.normalized,
            &file.file_name,
            &query_chars,
            &query_lower,
            &query_lower_str,
            query_lower_ascii,
        ) {
            matches.push(FuzzyMatch {
                root: canonical_project.to_path_buf(),
                path: file.path.clone(),
                file_name: file.file_name.clone(),
                indices,
                score,
            });
        }
    }

    matches.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.path.as_os_str().len().cmp(&b.path.as_os_str().len()))
            .then_with(|| a.path.cmp(&b.path))
    });
    matches.truncate(MAX_SEARCH_RESULTS);
    matches
}

fn should_skip_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "target"
            | "node_modules"
            | "dist"
            | "build"
            | "out"
            | ".next"
            | ".nuxt"
            | ".venv"
            | "venv"
            | "__pycache__"
            | ".cache"
            | ".gradle"
            | ".idea"
            | ".tox"
            | ".worktrees"
            | "DerivedData"
            | "Pods"
            | "zig-out"
            | ".zig-cache"
    ) || name.starts_with(".scratch-")
}

#[derive(Clone, Debug)]
struct IgnoreRule {
    prefix: String,
    pattern: String,
    dir_only: bool,
    anchored: bool,
    negated: bool,
}

fn read_gitignore(dir: &Path) -> Vec<IgnoreRule> {
    read_gitignore_in(dir, "")
}

fn read_gitignore_in(dir: &Path, rel_prefix: &str) -> Vec<IgnoreRule> {
    let path = dir.join(".gitignore");
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return Vec::new();
    };
    if !meta.is_file() || meta.len() > 64 * 1024 {
        return Vec::new();
    }
    let Ok(content) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut rules = Vec::new();
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (negated, rest) = match line.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        let (dir_only, rest) = match rest.strip_suffix('/') {
            Some(rest) => (true, rest),
            None => (false, rest),
        };
        let (anchored, rest) = match rest.strip_prefix('/') {
            Some(rest) => (true, rest),
            None => (rest.contains('/'), rest),
        };
        if rest.is_empty() {
            continue;
        }
        rules.push(IgnoreRule {
            prefix: rel_prefix.to_owned(),
            pattern: rest.to_owned(),
            dir_only,
            anchored,
            negated,
        });
    }
    rules
}

fn is_ignored(rules: &[IgnoreRule], rel_path: &str, name: &str, is_dir: bool) -> bool {
    let mut ignored = false;
    for rule in rules {
        if rule.dir_only && !is_dir {
            continue;
        }
        let local_path = if rule.prefix.is_empty() {
            rel_path
        } else if let Some(rest) = rel_path
            .strip_prefix(&rule.prefix)
            .and_then(|s| s.strip_prefix('/'))
        {
            rest
        } else {
            continue;
        };
        let target = if rule.anchored { local_path } else { name };
        if glob_match(&rule.pattern, target) {
            ignored = !rule.negated;
        }
    }
    ignored
}

fn glob_match(pattern: &str, text: &str) -> bool {
    if pattern.is_ascii() && text.is_ascii() {
        let p = pattern.as_bytes();
        let t = text.as_bytes();
        let (mut pi, mut ti) = (0usize, 0usize);
        let (mut star_p, mut star_t) = (None, 0usize);
        while ti < t.len() {
            if pi < p.len() && (p[pi] == b'?' || p[pi] == t[ti]) {
                pi += 1;
                ti += 1;
            } else if pi < p.len() && p[pi] == b'*' {
                star_p = Some(pi);
                star_t = ti;
                pi += 1;
            } else if let Some(sp) = star_p {
                pi = sp + 1;
                star_t += 1;
                ti = star_t;
            } else {
                return false;
            }
        }
        while pi < p.len() && p[pi] == b'*' {
            pi += 1;
        }
        return pi == p.len();
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn ascii_is_subsequence_ignore_case(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let mut ni = 0;
    for &b in haystack {
        if ni >= needle_lower.len() {
            return true;
        }
        if b.to_ascii_lowercase() == needle_lower[ni] {
            ni += 1;
        }
    }
    ni == needle_lower.len()
}

fn is_boundary(prev: Option<char>, current: char) -> bool {
    match prev {
        None => true,
        Some('/' | '_' | '-' | '.' | ' ') => true,
        Some(p) => p.is_lowercase() && current.is_uppercase(),
    }
}

fn fuzzy_score(
    path: &str,
    file_name: &str,
    query_chars: &[char],
    query_lower: &[char],
    query_lower_str: &str,
    query_lower_ascii: Option<&[u8]>,
) -> Option<(i64, Vec<usize>)> {
    if query_lower.is_empty() {
        return Some((0, Vec::new()));
    }
    if let Some(q_ascii) = query_lower_ascii
        && path.is_ascii()
        && !ascii_is_subsequence_ignore_case(path.as_bytes(), q_ascii)
    {
        return None;
    }
    let path_chars: Vec<char> = path.chars().collect();
    let path_lower: Vec<char> = path_chars
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    let name_start = path_chars.len().saturating_sub(file_name.chars().count());

    // Try matching strictly inside the filename first for a tighter, higher-signal match.
    let best = score_subsequence(
        &path_chars,
        &path_lower,
        query_chars,
        query_lower,
        name_start,
        name_start,
    )
    .or_else(|| {
        score_subsequence(
            &path_chars,
            &path_lower,
            query_chars,
            query_lower,
            0,
            name_start,
        )
    })?;

    let (mut score, indices) = best;
    let name_lower: String = file_name.to_lowercase();
    if name_lower == query_lower_str {
        score += 500;
    } else if name_lower.starts_with(query_lower_str) {
        score += 250;
    } else if name_lower.contains(query_lower_str) {
        score += 150;
    } else if indices.first().is_some_and(|&idx| idx >= name_start) {
        score += 100;
    }
    score -= (path_chars.len() / 4) as i64;
    Some((score, indices))
}

fn score_subsequence(
    path_chars: &[char],
    path_lower: &[char],
    query_chars: &[char],
    query_lower: &[char],
    start: usize,
    name_start: usize,
) -> Option<(i64, Vec<usize>)> {
    let mut indices = Vec::with_capacity(query_lower.len());
    let mut qi = 0usize;
    let mut score: i64 = 0;
    let mut prev_match: Option<usize> = None;

    for pi in start..path_lower.len() {
        if qi >= query_lower.len() {
            break;
        }
        if path_lower[pi] == query_lower[qi] {
            indices.push(pi);
            score += 10;
            if query_chars.get(qi) == Some(&path_chars[pi]) {
                score += 2;
            }
            if pi >= name_start {
                score += 8;
            }
            let prev_char = pi.checked_sub(1).and_then(|i| path_chars.get(i).copied());
            if is_boundary(prev_char, path_chars[pi]) {
                score += 20;
            }
            if let Some(prev) = prev_match {
                if pi == prev + 1 {
                    score += 15;
                } else {
                    score -= (pi - prev - 1) as i64;
                }
            }
            prev_match = Some(pi);
            qi += 1;
        }
    }
    (qi == query_lower.len()).then_some((score, indices))
}

#[cfg(test)]
mod tests {
    fn options(allow_outside: bool) -> PreviewOptions {
        PreviewOptions {
            allow_outside,
            include_png: true,
        }
    }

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

        let file = read(
            root.path(),
            &plan,
            None,
            state.path(),
            None,
            None,
            options(false),
        )
        .unwrap();
        assert_eq!(file.content.as_deref(), Some("# Routines\nHello\n"));
        assert!(!file.truncated);
        assert!(!file.is_binary);
        assert!(!file.is_directory);
        assert!(!file.matched_literal);

        let rel = read(
            root.path(),
            Path::new("docs/routines.md"),
            None,
            state.path(),
            None,
            None,
            options(false),
        )
        .unwrap();
        assert_eq!(rel.path, file.path);

        let dir = read(
            root.path(),
            &docs,
            None,
            state.path(),
            None,
            None,
            options(false),
        )
        .unwrap();
        assert!(dir.is_directory);
        assert_eq!(dir.content.as_deref(), Some("routines.md"));
    }

    #[test]
    fn prefers_literal_colon_digits_filename_when_present() {
        let root = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();

        let base = root.path().join("report");
        let literal = root.path().join("report:2026");
        fs::write(&base, "base report\n").unwrap();
        fs::write(&literal, "2026 report\n").unwrap();

        let ox_desk_core::file_links::LinkTarget::File(link) =
            ox_desk_core::file_links::classify("report:2026", root.path())
        else {
            panic!("expected file link");
        };
        let got = read(
            root.path(),
            &link.path,
            link.literal_path.as_deref(),
            state.path(),
            None,
            None,
            options(false),
        )
        .unwrap();
        assert!(got.matched_literal);
        assert_eq!(got.path, literal.canonicalize().unwrap());
        assert_eq!(got.content.as_deref(), Some("2026 report\n"));

        // When the literal `:digits` file does not exist, fall back to the line-stripped path.
        let ox_desk_core::file_links::LinkTarget::File(line_link) =
            ox_desk_core::file_links::classify("report:42", root.path())
        else {
            panic!("expected file link");
        };
        let fallback = read(
            root.path(),
            &line_link.path,
            line_link.literal_path.as_deref(),
            state.path(),
            None,
            None,
            options(false),
        )
        .unwrap();
        assert!(!fallback.matched_literal);
        assert_eq!(fallback.path, base.canonicalize().unwrap());
        assert_eq!(fallback.content.as_deref(), Some("base report\n"));

        // An escaping symlink at the literal path is refused rather than silently reading `base`.
        let outside_file = outside.path().join("secret.txt");
        fs::write(&outside_file, "secret").unwrap();
        let escaping = root.path().join("report:999");
        symlink(&outside_file, &escaping).unwrap();
        let ox_desk_core::file_links::LinkTarget::File(escape_link) =
            ox_desk_core::file_links::classify("report:999", root.path())
        else {
            panic!("expected file link");
        };
        assert!(
            read(
                root.path(),
                &escape_link.path,
                escape_link.literal_path.as_deref(),
                state.path(),
                None,
                None,
                options(false),
            )
            .is_err()
        );
    }

    #[test]
    fn expands_home_relative_paths_on_the_owning_host() {
        let home = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        let project = home.path().join("repo");
        fs::create_dir_all(&project).unwrap();
        let notes = project.join("notes.md");
        fs::write(&notes, "home relative\n").unwrap();

        let got = read(
            &project,
            Path::new("~/repo/notes.md"),
            None,
            state.path(),
            None,
            Some(home.path()),
            options(false),
        )
        .unwrap();
        assert_eq!(got.path, notes.canonicalize().unwrap());
        assert_eq!(got.content.as_deref(), Some("home relative\n"));
    }

    #[test]
    fn resolves_parent_components_through_in_workspace_symlinks() {
        let root = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        let releases = root.path().join("releases");
        let v2 = releases.join("v2");
        fs::create_dir_all(&v2).unwrap();
        fs::write(root.path().join("README.md"), "root readme\n").unwrap();
        let target = releases.join("README.md");
        fs::write(&target, "releases readme\n").unwrap();
        symlink(&v2, root.path().join("current")).unwrap();

        let ox_desk_core::file_links::LinkTarget::File(link) =
            ox_desk_core::file_links::classify("current/../README.md", root.path())
        else {
            panic!("expected file link");
        };
        let got = read(
            root.path(),
            &link.path,
            link.literal_path.as_deref(),
            state.path(),
            None,
            None,
            options(false),
        )
        .unwrap();
        assert_eq!(got.path, target.canonicalize().unwrap());
        assert_eq!(got.content.as_deref(), Some("releases readme\n"));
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

        assert!(
            read(
                root.path(),
                &outside_file,
                None,
                &state,
                Some(&codex),
                None,
                options(false)
            )
            .is_err()
        );
        assert!(
            read(
                root.path(),
                &escape_link,
                None,
                &state,
                Some(&codex),
                None,
                options(false)
            )
            .is_err()
        );

        fs::write(
            codex.join("codeox.toml"),
            "[host]\nallow_outside_workspace_preview = true\n",
        )
        .unwrap();
        assert!(allow_outside_in_config(Some(&codex)));
        let allowed = read(
            root.path(),
            &outside_file,
            None,
            &state,
            Some(&codex),
            None,
            options(allow_outside_in_config(Some(&codex))),
        )
        .unwrap();
        assert_eq!(allowed.content.as_deref(), Some("top secret"));

        let host_key = state.join("iroh-key.json");
        fs::write(&host_key, "{}").unwrap();
        assert!(
            read(
                root.path(),
                &host_key,
                None,
                &state,
                Some(&codex),
                None,
                options(true)
            )
            .is_err()
        );

        let api_keys = codex.join("ox-api-keys.json");
        fs::write(&api_keys, "{}").unwrap();
        assert!(
            read(
                root.path(),
                &api_keys,
                None,
                &state,
                Some(&codex),
                None,
                options(true)
            )
            .is_err()
        );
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
        fs::write(main_repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();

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
        let from_main = read(
            &main_repo,
            &target,
            None,
            state.path(),
            None,
            None,
            options(false),
        )
        .unwrap();
        assert_eq!(from_main.content.as_deref(), Some("Worktree plan\n"));

        // And reading a file in the main repo from the linked worktree succeeds.
        let main_file = main_repo.join("README.md");
        fs::write(&main_file, "Main readme\n").unwrap();
        let from_wt = read(
            &linked_wt,
            &main_file,
            None,
            state.path(),
            None,
            None,
            options(false),
        )
        .unwrap();
        assert_eq!(from_wt.content.as_deref(), Some("Main readme\n"));

        // An ancestor .git directory must never widen containment to sibling folders.
        let nested = main_repo.join("packages/sub");
        let sibling = main_repo.join("sibling.txt");
        fs::create_dir_all(&nested).unwrap();
        fs::write(&sibling, "sibling\n").unwrap();
        assert!(
            read(
                &nested,
                &sibling,
                None,
                state.path(),
                None,
                None,
                options(false)
            )
            .is_err()
        );
    }

    #[test]
    fn returns_complete_image_only_to_clients_that_display_pngs() {
        // Exercise the host reader on a real, packaged image without relying on the extension.
        let image = include_bytes!("../../packaging/ox-desktop.png");
        let project = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        let path = project.path().join("artifact");
        fs::write(&path, image).unwrap();
        let file = read(
            project.path(),
            &path,
            None,
            state.path(),
            None,
            None,
            options(false),
        )
        .unwrap();
        assert_eq!(file.png.unwrap().into_bytes(), image.as_slice());
        assert!(file.is_binary && file.content.is_none());
        let legacy = read(
            project.path(),
            &path,
            None,
            state.path(),
            None,
            None,
            PreviewOptions::default(),
        )
        .unwrap();
        assert!(legacy.is_binary && legacy.png.is_none());
    }

    #[test]
    fn flags_binary_and_truncates_utf8_on_char_boundary() {
        let root = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        let bin = root.path().join("image.bin");
        fs::write(&bin, b"\x89PNG\r\n\x1a\n\0\0\0").unwrap();
        let got = read(
            root.path(),
            &bin,
            None,
            state.path(),
            None,
            None,
            options(false),
        )
        .unwrap();
        assert!(got.is_binary);
        assert!(got.content.is_none());

        let big = root.path().join("big.txt");
        // Place a 2-byte UTF-8 character across MAX_PREVIEW_BYTES.
        let mut data = vec![b'a'; MAX_PREVIEW_BYTES - 1];
        data.extend_from_slice("étail".as_bytes());
        fs::write(&big, &data).unwrap();
        let got = read(
            root.path(),
            &big,
            None,
            state.path(),
            None,
            None,
            options(false),
        )
        .unwrap();
        assert!(!got.is_binary);
        assert!(got.truncated);
        assert_eq!(got.content.as_ref().unwrap().len(), MAX_PREVIEW_BYTES - 1);
    }

    #[test]
    fn bounds_large_directory_preview_to_sorted_prefix() {
        let root = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        let big_dir = root.path().join("dataset");
        fs::create_dir_all(&big_dir).unwrap();

        let mut expected = Vec::new();
        // Mix directories and files around `/` (ASCII 47) vs `-` (ASCII 45) boundaries.
        for name in ["item-000", "item-001", "item"] {
            let p = big_dir.join(name);
            if name == "item" {
                fs::create_dir(&p).unwrap();
                expected.push(format!("{name}/"));
            } else {
                fs::write(&p, "x").unwrap();
                expected.push(name.to_owned());
            }
        }
        for i in 0..260 {
            let name = format!("entry_{i:04}");
            if i % 10 == 0 {
                fs::create_dir(big_dir.join(&name)).unwrap();
                expected.push(format!("{name}/"));
            } else {
                fs::write(big_dir.join(&name), "x").unwrap();
                expected.push(name);
            }
        }
        expected.sort_unstable();
        let total_expected = expected.len() as u64;
        expected.truncate(MAX_DIRECTORY_ENTRIES);

        let got = read(
            root.path(),
            &big_dir,
            None,
            state.path(),
            None,
            None,
            options(false),
        )
        .unwrap();
        assert!(got.is_directory);
        assert!(got.truncated);
        assert_eq!(got.total_bytes, total_expected);
        let actual: Vec<&str> = got.content.as_deref().unwrap().lines().collect();
        assert_eq!(actual.len(), MAX_DIRECTORY_ENTRIES);
        assert_eq!(actual, expected);
    }

    #[test]
    fn fuzzy_search_ranks_exact_and_prefix_filename_matches_first() {
        let root = TempDir::new().unwrap();
        fs::create_dir_all(root.path().join("src/nested/deep")).unwrap();
        fs::create_dir_all(root.path().join("docs")).unwrap();
        fs::write(root.path().join("src/nested/deep/engine.rs"), "").unwrap();
        fs::write(root.path().join("src/engine_helper.rs"), "").unwrap();
        fs::write(root.path().join("src/engine.rs"), "").unwrap();
        fs::write(root.path().join("docs/my_engine_notes.md"), "").unwrap();

        let results = fuzzy_search(root.path(), "engine.rs").unwrap();
        let paths: Vec<_> = results.iter().map(|m| m.path.clone()).collect();
        assert_eq!(paths[0], PathBuf::from("src/engine.rs"));
        assert_eq!(paths[1], PathBuf::from("src/nested/deep/engine.rs"));
        assert!(!results[0].indices.is_empty());
        assert_eq!(results[0].file_name, "engine.rs");
        assert_eq!(results[0].root, fs::canonicalize(root.path()).unwrap());

        let prefix = fuzzy_search(root.path(), "eng").unwrap();
        assert!(prefix.iter().any(|m| m.path == Path::new("src/engine.rs")));
        assert!(
            prefix
                .iter()
                .any(|m| m.path == Path::new("src/engine_helper.rs"))
        );

        let empty_match = fuzzy_search(root.path(), "zzz_no_such_file").unwrap();
        assert!(empty_match.is_empty());

        let all = fuzzy_search(root.path(), "").unwrap();
        assert_eq!(all.len(), 4);
    }

    #[test]
    fn fuzzy_search_skips_git_target_node_modules_and_gitignore() {
        let root = TempDir::new().unwrap();
        fs::write(root.path().join(".gitignore"), "*.log\ngenerated/\n").unwrap();
        fs::create_dir_all(root.path().join(".git/objects")).unwrap();
        fs::create_dir_all(root.path().join("target/debug")).unwrap();
        fs::create_dir_all(root.path().join("node_modules/pkg")).unwrap();
        fs::create_dir_all(root.path().join("generated")).unwrap();
        fs::create_dir_all(root.path().join("src")).unwrap();

        fs::write(root.path().join(".git/config"), "").unwrap();
        fs::write(root.path().join("target/debug/app.rs"), "").unwrap();
        fs::write(root.path().join("node_modules/pkg/index.js"), "").unwrap();
        fs::write(root.path().join("generated/out.rs"), "").unwrap();
        fs::write(root.path().join("debug.log"), "").unwrap();
        fs::write(root.path().join("src/main.rs"), "").unwrap();

        let paths = fuzzy_search_paths(root.path(), "").unwrap();
        assert!(paths.contains(&PathBuf::from("src/main.rs")));
        assert!(!paths.iter().any(|p| p.starts_with(".git")));
        assert!(!paths.iter().any(|p| p.starts_with("target")));
        assert!(!paths.iter().any(|p| p.starts_with("node_modules")));
        assert!(!paths.iter().any(|p| p.starts_with("generated")));
        assert!(!paths.contains(&PathBuf::from("debug.log")));
    }

    #[test]
    fn fuzzy_search_blocks_escaping_symlinks_cycles_and_respects_entry_cap() {
        let root = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        fs::write(outside.path().join("secret.txt"), "nope").unwrap();
        fs::create_dir_all(root.path().join("src")).unwrap();
        fs::write(root.path().join("src/inside.txt"), "ok").unwrap();
        symlink(
            outside.path().join("secret.txt"),
            root.path().join("escaped.txt"),
        )
        .unwrap();
        symlink(outside.path(), root.path().join("escaped_dir")).unwrap();
        symlink(root.path(), root.path().join("src/loop")).unwrap();

        let paths = fuzzy_search_paths(root.path(), "").unwrap();
        assert_eq!(paths, vec![PathBuf::from("src/inside.txt")]);

        // Entry cap bounds large walks cleanly and still returns matches collected within budget.
        for i in 0..40 {
            fs::write(root.path().join(format!("file_{i:02}.rs")), "").unwrap();
        }
        let capped =
            fuzzy_search_with_limits(root.path(), "file_", 10, Duration::from_secs(5)).unwrap();
        assert!(!capped.is_empty() && capped.len() <= 10);

        // An already-expired deadline stops collecting entries immediately.
        let timed_out =
            fuzzy_search_with_limits(root.path(), "file_", 100, Duration::ZERO).unwrap();
        assert!(timed_out.is_empty());
    }

    #[test]
    fn glob_match_supports_ascii_fast_path_and_unicode() {
        assert!(glob_match("*.rs", "main.rs"));
        assert!(glob_match("src/**/lib.rs", "src/a/b/lib.rs"));
        assert!(glob_match("foo?bar", "fooXbar"));
        assert!(!glob_match("*.rs", "main.ts"));
        assert!(glob_match("caf?.*", "café.txt"));
        assert!(glob_match("*日本語*", "docs/日本語_notes.md"));
        assert!(!glob_match("caf?.txt", "cafe.md"));
    }
}
