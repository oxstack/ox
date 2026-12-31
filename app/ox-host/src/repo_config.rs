//! Repository `codeox.toml` `[actions.<name>]` and SHA-256-approved `[worktrees]` hooks.
//!
//! Persists per-repository SHA-256 hook approvals in a rollback-safe sidecar
//! (`approved-hooks-v1.json`) that preserves unknown fields, while honoring the
//! operator's `[host] trust_repo_worktree_hooks` setting in `$CODEX_HOME/codeox.toml`
//! (and `OX_TRUST_REPO_WORKTREE_HOOKS=1`).
use crate::subproc::{self, SubprocCommand};
use ox_desk_core::{
    host_protocol::{
        HookApprovalPrompt, ProjectActionOutcome, ProjectCommand, RepoActionView, WorktreeHookView,
        WorktreeHooksView,
    },
    settings_protocol::worktree_hooks,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs, io,
    path::{Component, Path, PathBuf},
    time::Duration,
};

pub(crate) const SIDECAR_FILE: &str = "approved-hooks-v1.json";
const SIDECAR_VERSION: u32 = 1;
const DEFAULT_HOOK_TIMEOUT: Duration = Duration::from_secs(60);
const HOOK_STREAM_CAP: usize = 32 * 1024;
const MAX_HASHED_SCRIPT_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SCRIPT_EXCERPT_CHARS: usize = 1200;

/// Whether the host operator enabled `[host] trust_repo_worktree_hooks = true`
/// in `$CODEX_HOME/codeox.toml` or `OX_TRUST_REPO_WORKTREE_HOOKS=1`.
pub(crate) fn trust_repo_worktree_hooks(codex_home: Option<&Path>) -> bool {
    worktree_hooks::environment_enabled() || configured_in_host_toml(codex_home)
}

fn configured_in_host_toml(codex_home: Option<&Path>) -> bool {
    let Some(dir) = codex_home else {
        return false;
    };
    let Ok(Some(doc)) = crate::worker_placement::read_document(&dir.join("codeox.toml")) else {
        return false;
    };
    doc.get("host")
        .and_then(|host| host.get(worktree_hooks::KEY))
        .and_then(toml_edit::Item::as_bool)
        .unwrap_or(false)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ApprovedSidecar {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    approvals: Vec<ApprovedRecord>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

fn default_version() -> u32 {
    SIDECAR_VERSION
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ApprovedRecord {
    repo: PathBuf,
    sha256: String,
    #[serde(default)]
    approved_at: i64,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

pub(crate) fn approved_digests_for_repo(
    state_dir: &Path,
    canonical_repo: &Path,
) -> BTreeSet<String> {
    let path = state_dir.join(SIDECAR_FILE);
    let Ok(bytes) = fs::read(&path) else {
        return BTreeSet::new();
    };
    let Ok(sidecar) = serde_json::from_slice::<ApprovedSidecar>(&bytes) else {
        return BTreeSet::new();
    };
    sidecar
        .approvals
        .into_iter()
        .filter(|rec| rec.repo == canonical_repo)
        .map(|rec| rec.sha256)
        .collect()
}

pub(crate) fn record_approvals(
    state_dir: &Path,
    canonical_repo: &Path,
    digests: &[String],
    now_unix: i64,
) -> io::Result<Vec<String>> {
    let valid: Vec<String> = digests
        .iter()
        .map(|d| d.trim().to_ascii_lowercase())
        .filter(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()))
        .collect();
    if valid.is_empty() {
        return Ok(Vec::new());
    }
    fs::create_dir_all(state_dir)?;
    let path = state_dir.join(SIDECAR_FILE);
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;

    let mut sidecar: ApprovedSidecar = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => ApprovedSidecar {
            version: SIDECAR_VERSION,
            approvals: Vec::new(),
            extra: Map::new(),
        },
        Err(e) => return Err(e),
    };
    sidecar.version = sidecar.version.max(SIDECAR_VERSION);

    let mut recorded = Vec::new();
    for digest in valid {
        let already = sidecar
            .approvals
            .iter()
            .any(|r| r.repo == canonical_repo && r.sha256 == digest);
        if !already {
            sidecar.approvals.push(ApprovedRecord {
                repo: canonical_repo.to_path_buf(),
                sha256: digest.clone(),
                approved_at: now_unix,
                extra: Map::new(),
            });
        }
        if !recorded.contains(&digest) {
            recorded.push(digest);
        }
    }
    ox_desk_core::state_file::write_json(&path, &sidecar)?;
    Ok(recorded)
}

/// Merge `other/approved-hooks-v1.json` into `state/approved-hooks-v1.json` during dual-engine takeover.
pub(crate) fn absorb_sidecar(state: &Path, other: &Path) -> io::Result<()> {
    let other_path = other.join(SIDECAR_FILE);
    let theirs: ApprovedSidecar = match fs::File::open(&other_path) {
        Ok(f) => serde_json::from_reader(io::BufReader::new(f))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if theirs.approvals.is_empty() && theirs.extra.is_empty() {
        return Ok(());
    }
    let state_path = state.join(SIDECAR_FILE);
    let mut ours: ApprovedSidecar = match fs::File::open(&state_path) {
        Ok(f) => serde_json::from_reader(io::BufReader::new(f))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => ApprovedSidecar {
            version: SIDECAR_VERSION,
            approvals: Vec::new(),
            extra: Map::new(),
        },
        Err(e) => return Err(e),
    };
    for (k, v) in theirs.extra {
        ours.extra.entry(k).or_insert(v);
    }
    for rec in theirs.approvals {
        if !ours
            .approvals
            .iter()
            .any(|r| r.repo == rec.repo && r.sha256 == rec.sha256)
        {
            ours.approvals.push(rec);
        }
    }
    ox_desk_core::state_file::write_json(&state_path, &ours)
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedAction {
    pub name: String,
    pub label: String,
    pub command: ProjectCommand,
    pub cwd_rel: Option<String>,
    pub exec_cwd: PathBuf,
    pub host: Option<String>,
    pub description: Option<String>,
    pub sha256: String,
    pub script_excerpt: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedHook {
    pub index: usize,
    pub kind: &'static str,
    pub label: String,
    pub command: ProjectCommand,
    pub sha256: String,
    pub script_excerpt: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct ParsedRepoConfig {
    pub canonical_repo: PathBuf,
    pub canonical_workspace: PathBuf,
    pub actions: Vec<ResolvedAction>,
    pub setup_hooks: Vec<ResolvedHook>,
    pub cleanup_hooks: Vec<ResolvedHook>,
}

pub(crate) fn resolve_repo_roots(checkout: &Path) -> Result<(PathBuf, PathBuf), String> {
    if !checkout.is_absolute() {
        return Err("Project folder must be an absolute path.".into());
    }
    let canonical_workspace = fs::canonicalize(checkout)
        .map_err(|_| format!("{} is not available on this host.", checkout.display()))?;
    let canonical_repo = ox_worktree::repo_root(&canonical_workspace)
        .ok()
        .and_then(|r| fs::canonicalize(r).ok())
        .unwrap_or_else(|| canonical_workspace.clone());
    Ok((canonical_repo, canonical_workspace))
}

fn resolve_contained_cwd(
    canonical_repo: &Path,
    canonical_workspace: &Path,
    cwd_opt: Option<&str>,
) -> Result<PathBuf, String> {
    let Some(raw) = cwd_opt.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(canonical_workspace.to_path_buf());
    };
    let rel = Path::new(raw);
    if rel.is_absolute()
        || rel.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(format!(
            "Action cwd {raw:?} must be a relative path strictly contained inside the workspace."
        ));
    }
    let candidate = canonical_workspace.join(rel);
    let resolved = if candidate.exists() {
        fs::canonicalize(&candidate)
            .map_err(|_| format!("Action cwd {raw:?} cannot be resolved inside the workspace."))?
    } else {
        return Err(format!(
            "Action cwd {raw:?} does not exist inside {}.",
            canonical_workspace.display()
        ));
    };
    if !resolved.is_dir() {
        return Err(format!("Action cwd {raw:?} is not a directory."));
    }
    if !ox_desk_core::projects::contains(canonical_workspace, &resolved)
        && !ox_desk_core::projects::contains(canonical_repo, &resolved)
    {
        return Err(format!(
            "Action cwd {raw:?} escapes the repository workspace."
        ));
    }
    Ok(resolved)
}

fn parse_command_value(val: &toml_edit::Value, context: &str) -> Result<ProjectCommand, String> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(format!("{context} cannot be empty."));
        }
        return Ok(ProjectCommand::Single(trimmed.to_owned()));
    }
    if let Some(arr) = val.as_array() {
        let mut argv = Vec::with_capacity(arr.len());
        for elem in arr.iter() {
            let arg = elem
                .as_str()
                .ok_or_else(|| format!("{context} array elements must be strings."))?;
            argv.push(arg.to_owned());
        }
        if argv.is_empty() || argv[0].trim().is_empty() {
            return Err(format!("{context} argv cannot be empty."));
        }
        return Ok(ProjectCommand::Argv(argv));
    }
    Err(format!(
        "{context} must be a command string or an argv array of strings."
    ))
}

fn parse_command_item(item: &toml_edit::Item, context: &str) -> Result<ProjectCommand, String> {
    let val = item.as_value().ok_or_else(|| {
        format!("{context} must be a command string or an argv array of strings.")
    })?;
    parse_command_value(val, context)
}

fn parse_hook_list(
    item: Option<&toml_edit::Item>,
    kind: &'static str,
    title_prefix: &str,
    canonical_repo: &Path,
    exec_cwd: &Path,
) -> Result<Vec<ResolvedHook>, String> {
    let Some(item) = item else {
        return Ok(Vec::new());
    };
    let arr = item
        .as_array()
        .ok_or_else(|| format!("[worktrees] {title_prefix} must be an array of commands."))?;
    let mut hooks = Vec::with_capacity(arr.len());
    for (index, elem) in arr.iter().enumerate() {
        let command = parse_command_value(elem, &format!("worktrees.{title_prefix}[{index}]"))?;
        let (sha256, script_excerpt) =
            compute_hook_digest(kind, canonical_repo, exec_cwd, &command);
        hooks.push(ResolvedHook {
            index,
            kind,
            label: format!("worktrees.{title_prefix}[{index}]"),
            command,
            sha256,
            script_excerpt,
        });
    }
    Ok(hooks)
}

/// Hash both the command definition AND the exact bytes of any workspace script files
/// referenced by the command, so modifying `./scripts/setup.sh` automatically changes
/// the SHA-256 and invalidates prior approvals.
pub(crate) fn compute_hook_digest(
    kind: &str,
    canonical_repo: &Path,
    exec_cwd: &Path,
    command: &ProjectCommand,
) -> (String, Option<String>) {
    let mut hasher = Sha256::new();
    hasher.update(b"ox-repo-hook-v1\0");
    hasher.update(kind.as_bytes());
    hasher.update([0]);
    if let Ok(rel_cwd) = exec_cwd.strip_prefix(canonical_repo) {
        hasher.update(rel_cwd.as_os_str().as_encoded_bytes());
    }
    hasher.update([0]);

    let tokens: Vec<String> = match command {
        ProjectCommand::Single(script) => {
            hasher.update(b"single\0");
            hasher.update(script.as_bytes());
            hasher.update([0]);
            extract_shell_candidate_paths(script)
        }
        ProjectCommand::Argv(argv) => {
            hasher.update(b"argv\0");
            hasher.update((argv.len() as u64).to_le_bytes());
            for arg in argv {
                hasher.update((arg.len() as u64).to_le_bytes());
                hasher.update(arg.as_bytes());
                hasher.update([0]);
            }
            argv.clone()
        }
    };

    let mut seen_files = BTreeSet::new();
    let mut first_excerpt: Option<String> = None;

    for token in tokens {
        let trimmed = token.trim_matches(['\'', '"', ';', '&', '|', '(', ')']);
        if trimmed.is_empty() || trimmed.starts_with('-') {
            continue;
        }
        for base in [exec_cwd, canonical_repo] {
            let candidate = base.join(trimmed);
            let Ok(canon) = fs::canonicalize(&candidate) else {
                continue;
            };
            if !ox_desk_core::projects::contains(canonical_repo, &canon) {
                continue;
            }
            if canon
                .components()
                .any(|c| c.as_os_str() == OsStr::new(".git"))
            {
                continue;
            }
            let Ok(meta) = fs::metadata(&canon) else {
                continue;
            };
            if !meta.is_file() || !seen_files.insert(canon.clone()) {
                continue;
            }
            let rel = canon
                .strip_prefix(canonical_repo)
                .unwrap_or(&canon)
                .as_os_str()
                .as_encoded_bytes();
            hasher.update(b"file\0");
            hasher.update((rel.len() as u64).to_le_bytes());
            hasher.update(rel);
            hasher.update([0]);
            if meta.len() <= MAX_HASHED_SCRIPT_BYTES
                && let Ok(bytes) = fs::read(&canon)
            {
                hasher.update((bytes.len() as u64).to_le_bytes());
                hasher.update(&bytes);
                if first_excerpt.is_none()
                    && let Ok(text) = std::str::from_utf8(&bytes)
                {
                    let display_rel = canon
                        .strip_prefix(canonical_repo)
                        .unwrap_or(&canon)
                        .display();
                    let snippet: String = text.chars().take(MAX_SCRIPT_EXCERPT_CHARS).collect();
                    let suffix = if text.chars().count() > MAX_SCRIPT_EXCERPT_CHARS {
                        "\n…"
                    } else {
                        ""
                    };
                    first_excerpt =
                        Some(format!("# {display_rel}\n{}{suffix}", snippet.trim_end()));
                }
            } else {
                // Unreadable or huge binary: bind digest to exact byte length so mutations still invalidate.
                hasher.update(b"oversize\0");
                hasher.update(meta.len().to_le_bytes());
            }
        }
    }

    (hex::encode(hasher.finalize()), first_excerpt)
}

fn extract_shell_candidate_paths(script: &str) -> Vec<String> {
    script
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')' | '='))
        .map(|w| w.trim_matches(['\'', '"']))
        .filter(|w| !w.is_empty() && !w.starts_with('-'))
        .map(str::to_owned)
        .collect()
}

/// Parse `[actions.<name>]` and `[worktrees]` from `checkout`'s nearest repository `codeox.toml`.
pub(crate) fn parse_repo_config(checkout: &Path) -> Result<ParsedRepoConfig, String> {
    let (canonical_repo, canonical_workspace) = resolve_repo_roots(checkout)?;
    let Some(doc) = crate::worker_placement::document(&canonical_workspace)? else {
        return Ok(ParsedRepoConfig {
            canonical_repo,
            canonical_workspace,
            actions: Vec::new(),
            setup_hooks: Vec::new(),
            cleanup_hooks: Vec::new(),
        });
    };

    let mut actions = Vec::new();
    if let Some(actions_item) = doc.get("actions") {
        let table = actions_item
            .as_table_like()
            .ok_or("[actions] in codeox.toml must be a table.")?;
        for (name, entry) in table.iter() {
            let trimmed_name = name.trim();
            if trimmed_name.is_empty()
                || trimmed_name.len() > 64
                || trimmed_name.chars().any(char::is_control)
            {
                return Err(format!(
                    "Action name {name:?} must be 1 to 64 printable characters."
                ));
            }
            let tbl = entry
                .as_table_like()
                .ok_or_else(|| format!("[actions.{name}] must be a table."))?;
            let cmd_item = tbl
                .get("command")
                .ok_or_else(|| format!("[actions.{name}] requires a `command` field."))?;
            let command = parse_command_item(cmd_item, &format!("actions.{name}.command"))?;
            let label = match tbl.get("label") {
                Some(v) => {
                    let s = v
                        .as_str()
                        .ok_or_else(|| format!("actions.{name}.label must be a string."))?
                        .trim();
                    if s.is_empty() || s.len() > 96 || s.chars().any(char::is_control) {
                        return Err(format!(
                            "actions.{name}.label must be 1 to 96 printable characters."
                        ));
                    }
                    s.to_owned()
                }
                None => trimmed_name.to_owned(),
            };
            let cwd_rel = match tbl.get("cwd") {
                Some(v) => {
                    let s = v
                        .as_str()
                        .ok_or_else(|| format!("actions.{name}.cwd must be a string."))?
                        .trim();
                    (!s.is_empty()).then(|| s.to_owned())
                }
                None => None,
            };
            let exec_cwd =
                resolve_contained_cwd(&canonical_repo, &canonical_workspace, cwd_rel.as_deref())?;
            let host = match tbl.get("host") {
                Some(v) => {
                    let s = v
                        .as_str()
                        .ok_or_else(|| format!("actions.{name}.host must be a string."))?
                        .trim();
                    if s.is_empty() || s.len() > 128 || s.chars().any(char::is_control) {
                        return Err(format!(
                            "actions.{name}.host must be 1 to 128 printable characters."
                        ));
                    }
                    Some(s.to_owned())
                }
                None => None,
            };
            let description = match tbl.get("description") {
                Some(v) => {
                    let s = v
                        .as_str()
                        .ok_or_else(|| format!("actions.{name}.description must be a string."))?
                        .trim();
                    (!s.is_empty()).then(|| s.chars().take(512).collect())
                }
                None => None,
            };
            let kind = format!("action:{trimmed_name}");
            let (sha256, script_excerpt) =
                compute_hook_digest(&kind, &canonical_repo, &exec_cwd, &command);
            actions.push(ResolvedAction {
                name: trimmed_name.to_owned(),
                label,
                command,
                cwd_rel,
                exec_cwd,
                host,
                description,
                sha256,
                script_excerpt,
            });
        }
    }

    let (setup_hooks, cleanup_hooks) = if let Some(wt_item) = doc.get("worktrees") {
        let tbl = wt_item
            .as_table_like()
            .ok_or("[worktrees] in codeox.toml must be a table.")?;
        let setup = parse_hook_list(
            tbl.get("setup"),
            "worktree_setup",
            "setup",
            &canonical_repo,
            &canonical_repo,
        )?;
        let cleanup = parse_hook_list(
            tbl.get("cleanup"),
            "worktree_cleanup",
            "cleanup",
            &canonical_repo,
            &canonical_repo,
        )?;
        (setup, cleanup)
    } else {
        (Vec::new(), Vec::new())
    };

    Ok(ParsedRepoConfig {
        canonical_repo,
        canonical_workspace,
        actions,
        setup_hooks,
        cleanup_hooks,
    })
}

/// Annotate a `Project` with its read-only `repo_actions` and `worktree_hooks` views.
pub(crate) fn project_views(
    first_folder: &Path,
    state_dir: &Path,
    codex_home: Option<&Path>,
) -> (Vec<RepoActionView>, Option<WorktreeHooksView>) {
    let Ok(parsed) = parse_repo_config(first_folder) else {
        return (Vec::new(), None);
    };
    let trusted_all = trust_repo_worktree_hooks(codex_home);
    let approved = approved_digests_for_repo(state_dir, &parsed.canonical_repo);

    let actions: Vec<RepoActionView> = parsed
        .actions
        .into_iter()
        .map(|a| RepoActionView {
            approved: trusted_all || approved.contains(&a.sha256),
            name: a.name,
            label: a.label,
            command_display: a.command.display_text(),
            cwd: a.cwd_rel,
            host: a.host,
            description: a.description,
            sha256: a.sha256,
        })
        .collect();

    let hooks = if parsed.setup_hooks.is_empty() && parsed.cleanup_hooks.is_empty() {
        None
    } else {
        Some(WorktreeHooksView {
            setup: parsed
                .setup_hooks
                .into_iter()
                .map(|h| WorktreeHookView {
                    index: h.index,
                    command_display: h.command.display_text(),
                    approved: trusted_all || approved.contains(&h.sha256),
                    sha256: h.sha256,
                })
                .collect(),
            cleanup: parsed
                .cleanup_hooks
                .into_iter()
                .map(|h| WorktreeHookView {
                    index: h.index,
                    command_display: h.command.display_text(),
                    approved: trusted_all || approved.contains(&h.sha256),
                    sha256: h.sha256,
                })
                .collect(),
        })
    };

    (actions, hooks)
}

pub(crate) fn unapproved_worktree_prompts(
    hooks: &[ResolvedHook],
    canonical_repo: &Path,
    target_worktree_cwd: &Path,
    state_dir: &Path,
    codex_home: Option<&Path>,
    inline_approved: &[String],
) -> Vec<HookApprovalPrompt> {
    if hooks.is_empty() || trust_repo_worktree_hooks(codex_home) {
        return Vec::new();
    }
    let mut approved = approved_digests_for_repo(state_dir, canonical_repo);
    for inline in inline_approved {
        approved.insert(inline.trim().to_ascii_lowercase());
    }
    hooks
        .iter()
        .filter(|h| !approved.contains(&h.sha256))
        .map(|h| HookApprovalPrompt {
            repo: canonical_repo.to_path_buf(),
            kind: h.kind.to_owned(),
            label: h.label.clone(),
            command_display: h.command.display_text(),
            cwd: target_worktree_cwd.to_path_buf(),
            sha256: h.sha256.clone(),
            script_excerpt: h.script_excerpt.clone(),
        })
        .collect()
}

pub(crate) fn run_worktree_hooks(
    hooks: &[ResolvedHook],
    canonical_repo: &Path,
    worktree_path: &Path,
    path_var: &OsStr,
) -> Result<(), String> {
    if hooks.is_empty() {
        return Ok(());
    }
    let exec_dir = if worktree_path.is_dir() {
        worktree_path
    } else {
        canonical_repo
    };
    let envs = [
        ("PATH", path_var),
        ("OX_WORKTREE_PATH", worktree_path.as_os_str()),
        ("OX_REPO_ROOT", canonical_repo.as_os_str()),
    ];
    for hook in hooks {
        let spec = to_subproc_command(&hook.command, path_var, exec_dir)?;
        let out = subproc::run(
            spec,
            exec_dir,
            &envs,
            DEFAULT_HOOK_TIMEOUT,
            HOOK_STREAM_CAP,
            HOOK_STREAM_CAP,
            None,
        )
        .map_err(|e| format!("{} failed: {}", hook.label, e.message(DEFAULT_HOOK_TIMEOUT)))?;
        if out.exit_code != Some(0) {
            let detail = subproc::combined_snippet(&out.stdout, &out.stderr, 600)
                .unwrap_or_else(|| format!("exited with {:?}", out.exit_code));
            return Err(format!("{} failed: {detail}", hook.label));
        }
    }
    Ok(())
}

fn to_subproc_command(
    command: &ProjectCommand,
    path_var: &OsStr,
    cwd: &Path,
) -> Result<SubprocCommand, String> {
    match command {
        ProjectCommand::Single(script) => Ok(SubprocCommand::Shell(script.clone())),
        ProjectCommand::Argv(argv) => {
            let first = &argv[0];
            let program = if first.contains('/') {
                let candidate = cwd.join(first);
                if candidate.is_file() {
                    candidate
                } else {
                    PathBuf::from(first)
                }
            } else {
                subproc::find_executable(path_var, first).unwrap_or_else(|| PathBuf::from(first))
            };
            let args: Vec<OsString> = argv[1..].iter().map(OsString::from).collect();
            Ok(SubprocCommand::Argv { program, args })
        }
    }
}

pub(crate) struct HostIdentity<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub labels: &'a [String],
}

fn matches_local_host(selector: &str, local: &HostIdentity<'_>) -> bool {
    let sel = selector.trim();
    if sel.is_empty() || sel.eq_ignore_ascii_case("local") || sel.eq_ignore_ascii_case("self") {
        return true;
    }
    if sel == local.id || sel.eq_ignore_ascii_case(local.name) {
        return true;
    }
    if let Some(wanted_label) = sel.strip_prefix("label:") {
        let wanted = wanted_label.trim();
        return local.labels.iter().any(|l| l.eq_ignore_ascii_case(wanted));
    }
    false
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_project_action(
    project: &Path,
    checkout_override: Option<&Path>,
    action_name: &str,
    automatic: bool,
    approved_sha256: Option<&str>,
    state_dir: &Path,
    codex_home: Option<&Path>,
    path_var: &OsStr,
    local_host: &HostIdentity<'_>,
    now_unix: i64,
) -> Result<ProjectActionOutcome, String> {
    let target_checkout = checkout_override.unwrap_or(project);
    let parsed = parse_repo_config(target_checkout)?;
    if let Some(co) = checkout_override {
        let (project_repo, project_ws) = resolve_repo_roots(project)?;
        if parsed.canonical_repo != project_repo
            && !ox_desk_core::projects::contains(&project_ws, &parsed.canonical_workspace)
        {
            return Err(format!(
                "Checkout {} does not belong to project {}.",
                co.display(),
                project.display()
            ));
        }
    }

    let action = parsed
        .actions
        .into_iter()
        .find(|a| a.name == action_name)
        .ok_or_else(|| {
            format!(
                "No [actions.{action_name}] entry is defined in {}/codeox.toml.",
                parsed.canonical_workspace.display()
            )
        })?;

    if let Some(digest) = approved_sha256.filter(|d| *d == action.sha256) {
        let _ = record_approvals(
            state_dir,
            &parsed.canonical_repo,
            &[digest.to_owned()],
            now_unix,
        );
    }

    if automatic && !trust_repo_worktree_hooks(codex_home) {
        let approved = approved_digests_for_repo(state_dir, &parsed.canonical_repo);
        if !approved.contains(&action.sha256) {
            return Ok(ProjectActionOutcome::ApprovalRequired {
                prompt: HookApprovalPrompt {
                    repo: parsed.canonical_repo,
                    kind: format!("action:{}", action.name),
                    label: action.label,
                    command_display: action.command.display_text(),
                    cwd: action.exec_cwd,
                    sha256: action.sha256,
                    script_excerpt: action.script_excerpt,
                },
            });
        }
    }

    if let Some(selector) = action.host.as_deref()
        && !matches_local_host(selector, local_host)
    {
        return Err(format!(
            "Action {:?} targets host selector {:?}, which does not match this host ({}). Switch to that paired host to run it.",
            action.label, selector, local_host.name
        ));
    }

    let envs = [
        ("PATH", path_var),
        ("OX_WORKTREE_PATH", parsed.canonical_workspace.as_os_str()),
        ("OX_REPO_ROOT", parsed.canonical_repo.as_os_str()),
    ];
    let spec = to_subproc_command(&action.command, path_var, &action.exec_cwd)?;
    let out = subproc::run(
        spec,
        &action.exec_cwd,
        &envs,
        DEFAULT_HOOK_TIMEOUT,
        HOOK_STREAM_CAP,
        HOOK_STREAM_CAP,
        None,
    )
    .map_err(|e| e.message(DEFAULT_HOOK_TIMEOUT))?;

    let mut output = subproc::combined_snippet(&out.stdout, &out.stderr, 4096);
    if out.stdout_truncated || out.stderr_truncated {
        match &mut output {
            Some(s) => s.push_str("\n[output truncated]"),
            None => output = Some("[output truncated]".into()),
        }
    }
    Ok(ProjectActionOutcome::Completed {
        exit_code: out.exit_code,
        output,
        host: Some(local_host.name.to_owned()),
        duration_ms: out.duration.as_millis() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_actions_and_worktree_hooks_enforces_cwd_containment_and_invalidates_sha256_on_script_change()
     {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        let scripts = repo.join("scripts");
        let sub = repo.join("sub");
        let state = root.join("state");
        let codex = root.join("codex");
        fs::create_dir_all(&scripts).unwrap();
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&codex).unwrap();
        fs::create_dir_all(repo.join(".git")).unwrap();

        let setup_script = scripts.join("setup.sh");
        crate::executable::write(
            &setup_script,
            "#!/bin/sh\nprintf '%s|%s\\n' \"$OX_REPO_ROOT\" \"$OX_WORKTREE_PATH\" > \"$OX_WORKTREE_PATH/.hook-ran\"\n",
        );

        fs::write(
            repo.join("codeox.toml"),
            r#"
[unknown_future_table]
flag = true

[actions.test]
label = "Run quick check"
command = ["sh", "-c", "printf 'ok:%s' \"$OX_REPO_ROOT\""]
cwd = "sub"
host = "label:linux-dev"
description = "Fast smoke test"

[worktrees]
setup = ["./scripts/setup.sh"]
cleanup = ["rm -f .hook-ran"]
"#,
        )
        .unwrap();

        let parsed = parse_repo_config(&repo).unwrap();
        assert_eq!(parsed.actions.len(), 1);
        assert_eq!(parsed.actions[0].label, "Run quick check");
        assert_eq!(parsed.actions[0].exec_cwd, sub);
        assert_eq!(parsed.setup_hooks.len(), 1);
        assert_eq!(parsed.cleanup_hooks.len(), 1);
        let original_sha = parsed.setup_hooks[0].sha256.clone();
        assert!(
            parsed.setup_hooks[0]
                .script_excerpt
                .as_deref()
                .unwrap()
                .contains("scripts/setup.sh")
        );

        // 1. Before approval and with trust_repo_worktree_hooks=false, hook prompts for approval.
        let prompts = unapproved_worktree_prompts(
            &parsed.setup_hooks,
            &repo,
            &repo,
            &state,
            Some(&codex),
            &[],
        );
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0].sha256, original_sha);

        // 2. Persist approval + verify unknown fields survive in approved-hooks-v1.json.
        record_approvals(&state, &repo, std::slice::from_ref(&original_sha), 100).unwrap();
        let mut raw_json: Value =
            serde_json::from_slice(&fs::read(state.join(SIDECAR_FILE)).unwrap()).unwrap();
        raw_json["future_meta"] = serde_json::json!("preserved");
        raw_json["approvals"][0]["future_entry"] = serde_json::json!(true);
        fs::write(
            state.join(SIDECAR_FILE),
            serde_json::to_vec(&raw_json).unwrap(),
        )
        .unwrap();

        assert!(
            unapproved_worktree_prompts(
                &parsed.setup_hooks,
                &repo,
                &repo,
                &state,
                Some(&codex),
                &[]
            )
            .is_empty()
        );

        // Run the setup hook and verify OX_REPO_ROOT & OX_WORKTREE_PATH env vars.
        let path_var = std::env::var_os("PATH").unwrap_or_default();
        run_worktree_hooks(&parsed.setup_hooks, &repo, &repo, &path_var).unwrap();
        let marker = fs::read_to_string(repo.join(".hook-ran")).unwrap();
        assert_eq!(
            marker.trim(),
            format!("{}|{}", repo.display(), repo.display())
        );

        // 3. Mutate the script file content -> SHA-256 changes and automatically invalidates approval!
        crate::executable::write(&setup_script, "#!/bin/sh\necho 'modified script'\n");
        let reparsed = parse_repo_config(&repo).unwrap();
        let modified_sha = reparsed.setup_hooks[0].sha256.clone();
        assert_ne!(original_sha, modified_sha);
        let prompts_after_edit = unapproved_worktree_prompts(
            &reparsed.setup_hooks,
            &repo,
            &repo,
            &state,
            Some(&codex),
            &[],
        );
        assert_eq!(prompts_after_edit.len(), 1);
        assert_eq!(prompts_after_edit[0].sha256, modified_sha);

        // 4. Setting `[host] trust_repo_worktree_hooks = true` in codex/codeox.toml overrides the gate.
        fs::write(
            codex.join("codeox.toml"),
            "[host]\ntrust_repo_worktree_hooks = true\n",
        )
        .unwrap();
        assert!(trust_repo_worktree_hooks(Some(&codex)));
        assert!(
            unapproved_worktree_prompts(
                &reparsed.setup_hooks,
                &repo,
                &repo,
                &state,
                Some(&codex),
                &[],
            )
            .is_empty()
        );

        // 5. Execute project action matching host selector `label:linux-dev`.
        let host_id = HostIdentity {
            id: "host-1",
            name: "workstation",
            labels: &["linux-dev".to_owned()],
        };
        let outcome = execute_project_action(
            &repo,
            None,
            "test",
            false,
            None,
            &state,
            Some(&codex),
            &path_var,
            &host_id,
            200,
        )
        .unwrap();
        match outcome {
            ProjectActionOutcome::Completed {
                exit_code, output, ..
            } => {
                assert_eq!(exit_code, Some(0));
                assert_eq!(
                    output.as_deref(),
                    Some(format!("ok:{}", repo.display()).as_str())
                );
            }
            other => panic!("expected Completed, got {other:?}"),
        }

        // Verify unknown fields in approved-hooks-v1.json survived later approval writes!
        record_approvals(&state, &repo, &[modified_sha], 300).unwrap();
        let after_json: Value =
            serde_json::from_slice(&fs::read(state.join(SIDECAR_FILE)).unwrap()).unwrap();
        assert_eq!(after_json["future_meta"], serde_json::json!("preserved"));
        assert_eq!(
            after_json["approvals"][0]["future_entry"],
            serde_json::json!(true)
        );

        // 6. Reject escaping `cwd = "../outside"`.
        fs::write(
            repo.join("codeox.toml"),
            "[actions.escape]\ncommand = 'pwd'\ncwd = '../state'\n",
        )
        .unwrap();
        assert!(parse_repo_config(&repo).is_err());
    }
}
