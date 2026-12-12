//! Directory navigation and workspace helpers for the paired operator's new-session picker.
use super::{App, DENY, ErrCode};
use crate::bridge;
use axum::{Json, http::StatusCode};
use ox_desk_core::{
    host_protocol::{Client, Scope, Server, VERSION},
    runtime::Route,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use tokio::io::BufReader;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ProjectAction {
    BrowseFolders {
        path: Option<PathBuf>,
        after: Option<String>,
        #[serde(default)]
        show_hidden: bool,
    },
    CreateFolder {
        parent: PathBuf,
        name: String,
    },
    CreateWorktree {
        repo: PathBuf,
        path: PathBuf,
        branch: String,
    },
    ChooseProject {
        path: PathBuf,
        route: Route,
    },
}
fn folder(path: Option<PathBuf>) -> Result<PathBuf, ErrCode> {
    path.or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .filter(|p| p.is_absolute())
        .and_then(|p| p.canonicalize().ok())
        .filter(|p| p.is_dir())
        .ok_or(StatusCode::BAD_REQUEST)
}
fn canonical_with_ancestor_fallback(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    if let Ok(canonical) = path.canonicalize() {
        return Some(canonical);
    }
    let mut tail = Vec::new();
    let mut cur = path;
    loop {
        match cur.canonicalize() {
            Ok(mut base) => {
                for part in tail.into_iter().rev() {
                    base.push(part);
                }
                return Some(base);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let name = cur.file_name()?;
                let parent = cur.parent()?;
                tail.push(name.to_os_string());
                cur = parent;
            }
            Err(_) => return None,
        }
    }
}
fn valid_branch_name(branch: &str) -> bool {
    let branch = branch.trim();
    !branch.is_empty()
        && branch.len() <= 200
        && !branch.starts_with('-')
        && !branch.contains("..")
        && !branch.chars().any(|c| c.is_control() || c.is_whitespace())
}
fn listing(path: &Path, after: Option<String>, show_hidden: bool) -> Result<Value, ErrCode> {
    // Keep only the smallest page of names beyond the cursor, even in huge directories.
    let mut names = std::collections::BTreeSet::new();
    for item in std::fs::read_dir(path)
        .map_err(|_| StatusCode::FORBIDDEN)?
        .flatten()
    {
        let Ok(name) = item.file_name().into_string() else {
            continue;
        };
        if after.as_ref().is_some_and(|last| name <= *last)
            || (!show_hidden && name.starts_with('.'))
        {
            continue;
        }
        if item
            .file_type()
            .is_ok_and(|kind| kind.is_dir() || kind.is_symlink() && item.path().is_dir())
        {
            names.insert(name);
            if names.len() > 101 {
                names.pop_last();
            }
        }
    }
    let more = names.len() > 100;
    if more {
        names.pop_last();
    }
    Ok(json!({"path":path,"parent":path.parent(),"folders":names,"more":more}))
}

/// Make one new folder named `name` directly inside the existing folder `parent`
/// (`host_protocol::CREATE_FOLDER`). Only the last component is created, never a
/// missing parent. A refusal is `{"error"}` with a sentence the client shows.
fn create_folder(parent: &Path, name: &str) -> Value {
    if let Some(why) = ox_desk_core::host_protocol::folder_name_error(name) {
        return json!({"error": why});
    }
    let name = name.trim();
    let Ok(dir) = folder(Some(parent.to_path_buf())) else {
        return json!({
            "error": format!("{} is not a folder on this host.", parent.display())
        });
    };
    let target = dir.join(name);
    if let Err(error) = std::fs::create_dir(&target) {
        let error = match error.kind() {
            std::io::ErrorKind::AlreadyExists => {
                format!("{name} already exists in {}.", dir.display())
            }
            std::io::ErrorKind::PermissionDenied => {
                format!("The host may not create folders in {}.", dir.display())
            }
            _ => format!(
                "The host could not create {name}: {}",
                super::remote_settings::safe_error(&error.to_string())
            ),
        };
        return json!({"error": error});
    }
    match target.canonicalize() {
        Ok(path) => json!({"path": path, "parent": dir}),
        Err(_) => json!({"error": format!("The host could not open the new folder {name}.")}),
    }
}

pub(super) async fn apply(
    app: &App,
    id: &str,
    action: ProjectAction,
) -> Result<Json<Value>, ErrCode> {
    let active = app.state.clone();
    let id = id.to_owned();
    match action {
        ProjectAction::BrowseFolders {
            path,
            after,
            show_hidden,
        } => {
            let rows = tokio::task::spawn_blocking(move || {
                let dir = folder(path)?;
                listing(&dir, after, show_hidden)
            })
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
            if !active.lock().unwrap().alive(&id) {
                return Err(DENY);
            }
            Ok(Json(rows))
        }
        ProjectAction::CreateFolder { parent, name } => {
            let created = tokio::task::spawn_blocking(move || create_folder(&parent, &name))
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            if !active.lock().unwrap().alive(&id) {
                return Err(DENY);
            }
            Ok(Json(created))
        }
        ProjectAction::CreateWorktree { repo, path, branch } => {
            if !path.is_absolute() || !valid_branch_name(&branch) {
                return Err(StatusCode::BAD_REQUEST);
            }
            let created = tokio::task::spawn_blocking(move || {
                let repo = folder(Some(repo))?;
                let Some(parent) = path.parent() else {
                    return Err(StatusCode::BAD_REQUEST);
                };
                let Some(leaf) = path.file_name().and_then(|n| n.to_str()) else {
                    return Err(StatusCode::BAD_REQUEST);
                };
                if ox_desk_core::host_protocol::folder_name_error(leaf).is_some() {
                    return Err(StatusCode::BAD_REQUEST);
                }
                let parent = folder(Some(parent.to_path_buf()))?;
                let target = parent.join(leaf);
                if target.exists() {
                    return Err(StatusCode::CONFLICT);
                }
                let output = Command::new("git")
                    .current_dir(&repo)
                    .args(["worktree", "add", "-b", branch.trim()])
                    .arg(&target)
                    .stdin(Stdio::null())
                    .output()
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    return Ok::<_, ErrCode>(json!({
                        "error": super::remote_settings::safe_error(&stderr)
                    }));
                }
                let canonical = target.canonicalize().map_err(|_| StatusCode::BAD_REQUEST)?;
                Ok::<_, ErrCode>(json!({"path": canonical, "branch": branch.trim()}))
            })
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
            if !active.lock().unwrap().alive(&id) {
                return Err(DENY);
            }
            Ok(Json(created))
        }
        ProjectAction::ChooseProject { path, route } => {
            if !path.is_absolute() {
                return Err(StatusCode::BAD_REQUEST);
            }
            let (dir, missing_fallback) =
                tokio::task::spawn_blocking(move || match folder(Some(path.clone())) {
                    Ok(dir) => Ok((Some(dir), None)),
                    Err(_)
                        if path
                            .symlink_metadata()
                            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
                    {
                        let candidate = canonical_with_ancestor_fallback(&path);
                        Ok((None, Some((path, candidate))))
                    }
                    Err(code) => Err(code),
                })
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
            if !active.lock().unwrap().alive(&id) {
                return Err(DENY);
            }
            // Desktop can open a project before sign-in and configure its first route there.
            // The session host checks the selected route when starting a runtime.
            let class = active.lock().unwrap().device_class(&id).ok_or(DENY)?;
            let dir = if dir.is_none() || class == crate::admin::DeviceClass::Phone {
                let hello = tokio::time::timeout(Duration::from_secs(5), async {
                    let mut conn = bridge::connect(&app.host).await?;
                    bridge::write(&mut conn, &Client::Hello { version: VERSION }).await?;
                    let bytes = bridge::line(&mut BufReader::new(conn), &mut Vec::new()).await?;
                    Ok::<_, std::io::Error>(serde_json::from_slice::<Server>(&bytes)?)
                })
                .await
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                let Server::Hello {
                    projects, routes, ..
                } = hello
                else {
                    return Err(DENY);
                };
                if class == crate::admin::DeviceClass::Phone
                    && !(routes.contains(&route) || route.is_api())
                {
                    return Err(DENY);
                }
                match dir {
                    Some(dir) => dir,
                    None => {
                        let Some((requested, candidate)) = missing_fallback else {
                            return Err(StatusCode::BAD_REQUEST);
                        };
                        if projects.contains(&requested) {
                            requested
                        } else if let Some(candidate) = candidate.filter(|c| projects.contains(c)) {
                            candidate
                        } else {
                            return Err(StatusCode::BAD_REQUEST);
                        }
                    }
                }
            } else {
                dir.ok_or(StatusCode::BAD_REQUEST)?
            };
            if !active.lock().unwrap().alive(&id) {
                return Err(DENY);
            }
            app.discovered.lock().unwrap().insert(Scope {
                project: dir.clone(),
                route,
            });
            Ok(Json(json!({"project":dir})))
        }
    }
}
