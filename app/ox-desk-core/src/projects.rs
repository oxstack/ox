//! Rules for projects defined on a host, shared by the host and its clients.
use crate::host_protocol::{Project, ProjectCheckout, ProjectWorkers};
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
};

/// Whether `path` is `folder` or inside it. Compares whole path components, so
/// `/a/ox-background` is not inside `/a/ox`. Neither path is resolved on disk.
pub fn contains(folder: &Path, path: &Path) -> bool {
    fn normal(p: &Path) -> Vec<Component<'_>> {
        p.components()
            .filter(|c| !matches!(c, Component::CurDir))
            .collect()
    }
    let (folder, path) = (normal(folder), normal(path));
    !folder.is_empty() && path.starts_with(&folder)
}

/// The project a session working in `cwd` belongs to: the one with the longest folder
/// that contains `cwd`. None means the session is unassigned.
pub fn owner<'a>(projects: &'a [Project], cwd: &Path) -> Option<&'a Project> {
    projects
        .iter()
        .flat_map(|p| p.folders.iter().map(move |f| (f, p)))
        .filter(|(folder, _)| contains(folder, cwd))
        .max_by_key(|(folder, _)| folder.components().count())
        .map(|(_, project)| project)
}

/// Every project with a folder that contains `cwd`, the innermost first: ordered by the
/// longest such folder. The first is `owner`. Worker rules are read through this list,
/// so an enclosing project's rule applies where a nested project does not set one.
pub fn owners<'a>(projects: &'a [Project], cwd: &Path) -> Vec<&'a Project> {
    let mut found: Vec<(usize, &Project)> = projects
        .iter()
        .filter_map(|p| {
            p.folders
                .iter()
                .filter(|f| contains(f, cwd))
                .map(|f| f.components().count())
                .max()
                .map(|depth| (depth, p))
        })
        .collect();
    found.sort_by_key(|a| std::cmp::Reverse(a.0));
    found.into_iter().map(|(_, p)| p).collect()
}

/// Checkouts outside every project folder, which a client lists as unassigned folders.
pub fn unassigned<'a>(
    projects: &'a [Project],
    checkouts: &'a [ProjectCheckout],
) -> impl Iterator<Item = &'a ProjectCheckout> + 'a {
    checkouts
        .iter()
        .filter(move |c| owner(projects, &c.path).is_none())
}

/// The name a project made from one folder gets: the folder's last component, with
/// control characters (such as a newline) shown as spaces, so it is always a valid name.
pub fn folder_name(folder: &Path) -> String {
    let clean = |n: String| {
        n.chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>()
            .trim()
            .to_owned()
    };
    folder
        .file_name()
        .map(|n| clean(n.to_string_lossy().into_owned()))
        .filter(|n| !n.is_empty())
        .or_else(|| Some(clean(folder.display().to_string())).filter(|n| !n.is_empty()))
        .unwrap_or_else(|| "Folder".to_owned())
}

/// The name as stored, or why it cannot be used.
pub fn name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Give the project a name.".into());
    }
    if name.chars().any(char::is_control) {
        return Err("A project name cannot contain control characters.".into());
    }
    Ok(name.to_owned())
}

/// Finds a project by its id, or else by a name no other project has: an exact match
/// first, then one that differs only in case.
pub fn find<'a>(projects: &'a [Project], key: &str) -> Result<&'a Project, String> {
    if let Some(p) = projects.iter().find(|p| p.id == key) {
        return Ok(p);
    }
    let key = key.trim();
    let mut named: Vec<_> = projects.iter().filter(|p| p.name == key).collect();
    if named.is_empty() {
        named = projects
            .iter()
            .filter(|p| p.name.to_lowercase() == key.to_lowercase())
            .collect();
    }
    match named.as_slice() {
        [one] => Ok(one),
        [] => Err(format!("No project is called {key}.")),
        _ => Err(format!(
            "More than one project is called {key}. Use its id: {}.",
            named
                .iter()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Checks the rules every saved set of projects keeps. Folders are compared as given;
/// the host canonicalises them before it calls this.
pub fn validate(projects: &[Project]) -> Result<(), String> {
    let mut owners: BTreeMap<&Path, &str> = BTreeMap::new();
    let mut ids = std::collections::BTreeSet::new();
    for project in projects {
        if project.id.is_empty() || !ids.insert(project.id.as_str()) {
            return Err(format!("Project {} needs a unique id.", project.name));
        }
        name(&project.name)?;
        if project.folders.is_empty() {
            return Err(format!("{} needs at least one folder.", project.name));
        }
        for folder in &project.folders {
            if !folder.is_absolute() {
                return Err(format!(
                    "{} is not an absolute path on this host.",
                    folder.display()
                ));
            }
            if let Some(other) = owners.insert(folder, &project.name) {
                return Err(if other == project.name {
                    format!("{} is listed twice in {other}.", folder.display())
                } else {
                    format!(
                        "{} already belongs to {other}. A folder can be in one project only.",
                        folder.display()
                    )
                });
            }
        }
    }
    Ok(())
}

/// The longest wall-clock limit a worker can have: one week.
pub const MAX_WORKER_MINUTES: u32 = 7 * 24 * 60;

/// Checks a project's worker rules. Returns a sentence for the user naming the setting.
pub fn validate_workers(workers: &ProjectWorkers) -> Result<(), String> {
    fn selector(key: &str, value: &str) -> Result<(), String> {
        if value.trim().is_empty() || value.len() > 128 {
            return Err(format!(
                "The placement {key} needs a host name or selector of 1 to 128 characters."
            ));
        }
        if value.chars().any(char::is_control) {
            return Err(format!(
                "The placement {key} cannot contain control characters."
            ));
        }
        Ok(())
    }
    if let Some(placement) = &workers.placement {
        if let Some(host) = &placement.default {
            selector("default", host)?;
        }
        if let Some(os) = &placement.os {
            selector("os", os)?;
        }
        for (name, host) in &placement.named {
            if name.trim().is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
                return Err("A placement rule needs a name of 1 to 128 characters.".into());
            }
            if matches!(name.as_str(), "os" | "default") {
                return Err(format!(
                    "{name} is not a placement rule name. Set it as the placement {name} instead."
                ));
            }
            selector(&format!("rule {name}"), host)?;
        }
    }
    if workers.background_placement.as_ref().is_some_and(|name| {
        name.trim().is_empty()
            || name.len() > 128
            || name.chars().any(char::is_control)
            || matches!(name.as_str(), "default" | "os")
    }) {
        return Err("Use a named placement rule or off for the background preference.".into());
    }
    if workers.result_max_age_days == Some(0) {
        return Err("Keep results for at least one day.".into());
    }
    if workers
        .default_max_minutes
        .is_some_and(|m| m == 0 || m > MAX_WORKER_MINUTES)
    {
        return Err("The default worker time limit must be between 1 and 10080 minutes.".into());
    }
    if workers.max_per_parent == Some(0) {
        return Err(
            "Allow at least one worker per session, or remove the limit to allow any number."
                .into(),
        );
    }
    if let Some(routes) = &workers.allowed_routes {
        if routes.is_empty() {
            return Err(
                "Allow at least one route, or remove the route limit to allow every route.".into(),
            );
        }
        for route in routes {
            if !route.runtime.supports_workers() {
                return Err(format!("{} does not run OX workers.", route.runtime.name()));
            }
            if route.is_api() && !route.runtime.supports_api() {
                return Err(format!(
                    "{} uses its Google account and takes no OX API alias.",
                    route.runtime.name()
                ));
            }
            if !route.is_api() && route.runtime == crate::runtime::Runtime::OpenCode {
                return Err(
                    "OpenCode runs on OX API models and has no subscription route. Use opencode:ALIAS."
                        .into(),
                );
            }
            if let crate::runtime::Billing::Api(alias) = &route.billing
                && (alias.trim().is_empty() || alias.len() > 256 || alias.starts_with('-'))
            {
                return Err("An API route needs an ox model alias of up to 256 bytes.".into());
            }
        }
    }
    if let Some(route) = &workers.default_route {
        if !route.runtime.supports_workers() {
            return Err(format!("{} does not run OX workers.", route.runtime.name()));
        }
        if route.is_api() && !route.runtime.supports_api() {
            return Err(format!(
                "{} uses its Google account and takes no OX API alias.",
                route.runtime.name()
            ));
        }
        if !route.is_api() && route.runtime == crate::runtime::Runtime::OpenCode {
            return Err(
                "OpenCode runs on OX API models and has no subscription route. Use opencode:ALIAS."
                    .into(),
            );
        }
    }
    Ok(())
}

/// The setting names `ox host project workers` and clients use for each `ProjectWorkers`
/// field, in display order. `placement.NAME` sets a named rule.
pub const WORKER_SETTINGS: [&str; 14] = [
    "placement.default",
    "placement.os",
    "background_placement",
    "results",
    "result_max_age_days",
    "default_route",
    "default_max_minutes",
    "allowed_routes",
    "max_permission",
    "max_per_parent",
    "approvals",
    "parent_read_commands",
    "yolo_grant",
    "placement.NAME",
];

/// Reads a worker route. Codex and Claude take an optional API alias,
/// Antigravity uses its account, and OpenCode requires an API alias.
pub fn parse_route(text: &str) -> Result<crate::runtime::Route, String> {
    use crate::runtime::Runtime;
    let (runtime, alias) = match text.trim().split_once(':') {
        Some((r, a)) => (r.trim(), Some(a.trim().to_owned())),
        None => (text.trim(), None),
    };
    if runtime == "acp" {
        let name = alias
            .as_deref()
            .filter(|n| !n.is_empty())
            .ok_or_else(|| format!("{text:?} names no ACP profile. Use acp:PROFILE."))?;
        crate::links::acp::validate_profile_name(name)?;
        return Ok(crate::runtime::Route::acp_profile(name));
    }
    let runtime = match runtime {
        "codex" => Runtime::Codex,
        "claude" => Runtime::Claude,
        "antigravity" | "agy" => Runtime::Antigravity,
        "opencode" => Runtime::OpenCode,
        _ => {
            return Err(format!(
                "{text:?} is not a worker route. Use codex, claude, antigravity, codex:ALIAS, claude:ALIAS or opencode:ALIAS."
            ));
        }
    };
    if alias.is_some() && !runtime.supports_api() {
        return Err("Antigravity uses its Google account and takes no OX API alias.".into());
    }
    if runtime == Runtime::OpenCode && alias.is_none() {
        return Err("OpenCode runs on OX API models. Use opencode:ALIAS.".into());
    }
    if let Some(alias) = alias.as_deref() {
        if alias.is_empty() {
            return Err(format!("{text:?} names no API model alias."));
        }
        if alias.len() > 256 || alias.starts_with('-') || alias.chars().any(char::is_control) {
            return Err("An API route needs an ox model alias of up to 256 bytes.".into());
        }
    }
    Ok(runtime.route(alias))
}

/// Reads the route a new thread starts on, as typed: `codex`, `claude` or
/// `antigravity` (or `agy`), with `:ALIAS` for an OX API model where that runtime
/// takes one, or `opencode:ALIAS`, which always names one. `route_text` writes it back.
pub fn parse_thread_route(text: &str) -> Result<crate::runtime::Route, String> {
    use crate::runtime::Runtime;
    let (runtime, alias) = match text.trim().split_once(':') {
        Some((r, a)) => (r.trim(), Some(a.trim())),
        None => (text.trim(), None),
    };
    if runtime == "acp" {
        let name = alias
            .filter(|n| !n.is_empty())
            .ok_or_else(|| format!("{text:?} names no ACP profile. Use acp:PROFILE."))?;
        crate::links::acp::validate_profile_name(name)?;
        let route = crate::runtime::Route::acp_profile(name);
        validate_thread_route(&route)?;
        return Ok(route);
    }
    let runtime = match runtime {
        "codex" | "claude" => return parse_route(text),
        "antigravity" | "agy" => Runtime::Antigravity,
        "opencode" => Runtime::OpenCode,
        "oxa" => Runtime::Oxa,
        _ => {
            return Err(format!(
                "{text:?} is not a route. Use codex, claude, antigravity, codex:ALIAS, claude:ALIAS, opencode:ALIAS or oxa:ALIAS."
            ));
        }
    };
    let route = runtime.route(alias.map(str::to_owned));
    validate_thread_route(&route)?;
    Ok(route)
}

/// The routes a host can offer every client for a new thread: Antigravity uses its
/// Google account and takes no API model, OpenCode runs on an OX API model only, and
/// an alias is a short line.
pub fn validate_thread_route(route: &crate::runtime::Route) -> Result<(), String> {
    use crate::runtime::{Billing, Runtime};
    match (&route.billing, route.runtime) {
        (Billing::Subscription, Runtime::OpenCode) => Err(
            "OpenCode runs on OX API models and has no subscription route. Use opencode:ALIAS."
                .into(),
        ),
        (Billing::Subscription, Runtime::Oxa) => {
            Err("Oxa requires an OX API model. Use oxa:ALIAS.".into())
        }
        (Billing::Api(_), Runtime::Antigravity) if route.is_acp_profile() => Ok(()),
        (Billing::Api(_), Runtime::Antigravity) => {
            Err("Antigravity uses its own Google account and takes no API model.".into())
        }
        (Billing::Api(alias), _)
            if alias.trim().is_empty()
                || alias.len() > 256
                || alias.trim() != alias
                || alias.chars().any(char::is_control) =>
        {
            Err(format!("{alias:?} is not an API model alias."))
        }
        _ => Ok(()),
    }
}

/// A route as `parse_route` reads it.
pub fn route_text(route: &crate::runtime::Route) -> String {
    if let Some(acp) = route.acp_profile_name() {
        return format!("acp:{acp}");
    }
    let runtime = if route.runtime == crate::runtime::Runtime::Oxa {
        "oxa"
    } else {
        route.runtime.executable()
    };
    match &route.billing {
        crate::runtime::Billing::Subscription => runtime.to_owned(),
        crate::runtime::Billing::Api(alias) => format!("{runtime}:{alias}"),
    }
}

/// Removes repeated folders while keeping the first occurrence's position.
pub fn dedup_folders(folders: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = std::collections::BTreeSet::new();
    folders
        .into_iter()
        .filter(|f| seen.insert(f.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_thread_route_reads_every_session_runtime_and_writes_back() {
        use crate::runtime::Runtime;
        for (text, route) in [
            ("codex", Runtime::Codex.route(None)),
            (
                "claude:fixture/demo",
                Runtime::Claude.route(Some("fixture/demo".into())),
            ),
            (" antigravity ", Runtime::Antigravity.route(None)),
            ("agy", Runtime::Antigravity.route(None)),
            (
                "opencode:sonnet",
                Runtime::OpenCode.route(Some("sonnet".into())),
            ),
        ] {
            let parsed = parse_thread_route(text).unwrap();
            assert_eq!(parsed, route, "{text}");
            assert_eq!(parse_thread_route(&route_text(&parsed)).unwrap(), route);
        }
        for bad in [
            "",
            "gpt",
            "antigravity:x",
            "opencode",
            "codex:",
            "opencode: ",
        ] {
            assert!(parse_thread_route(bad).is_err(), "{bad:?}");
        }
        // OpenCode has no subscription route.
        for error in [
            validate_thread_route(&Runtime::OpenCode.route(None)).unwrap_err(),
            parse_thread_route("opencode").unwrap_err(),
        ] {
            assert_eq!(
                error,
                "OpenCode runs on OX API models and has no subscription route. Use opencode:ALIAS."
            );
        }
        assert!(validate_thread_route(&Runtime::Codex.route(Some("a\nb".into()))).is_err());
        assert!(validate_thread_route(&Runtime::Codex.route(Some(" a".into()))).is_err());
        // Antigravity uses its Google account, and OpenCode requires an OX API alias.
        assert_eq!(
            parse_route("antigravity"),
            Ok(Runtime::Antigravity.route(None))
        );
        assert_eq!(
            parse_route("opencode:sonnet"),
            Ok(Runtime::OpenCode.route(Some("sonnet".into())))
        );
        assert!(parse_route("opencode").is_err());
        assert!(parse_route("opencode:-bad").is_err());
        assert!(parse_route("opencode:a\nb").is_err());
    }

    fn project(id: &str, folders: &[&str]) -> Project {
        Project {
            id: id.into(),
            name: id.into(),
            repository: None,
            repository_id: None,
            folders: folders.iter().map(PathBuf::from).collect(),
            pinned_at: None,
            workers: None,
            new_session: None,
            yolo_grant_folders: Vec::new(),
            repo_actions: Vec::new(),
            worktree_hooks: None,
        }
    }

    #[test]
    fn the_longest_containing_folder_owns_a_session() {
        let projects = [
            project("ox", &["/a/ox"]),
            project("docs", &["/a/ox/docs", "/b/docs"]),
            project("bg", &["/a/ox-background-updates"]),
        ];
        let owner = |cwd: &str| owner(&projects, Path::new(cwd)).map(|p| p.id.as_str());
        assert_eq!(owner("/a/ox"), Some("ox"));
        assert_eq!(owner("/a/ox/"), Some("ox"));
        assert_eq!(owner("/a/ox/./src"), Some("ox"));
        assert_eq!(owner("/a/ox/src/main.rs"), Some("ox"));
        assert_eq!(owner("/a/ox/docs"), Some("docs"));
        assert_eq!(owner("/a/ox/docs/design/x"), Some("docs"));
        assert_eq!(owner("/a/ox/docsy"), Some("ox"));
        assert_eq!(owner("/b/docs/a"), Some("docs"));
        assert_eq!(owner("/a/ox-background-updates/x"), Some("bg"));
        assert_eq!(owner("/a/ox-other"), None);
        assert_eq!(owner("/a"), None);
        assert_eq!(owner("/"), None);
        assert_eq!(owner("relative/a/ox"), None);
        let all = |cwd: &str| {
            owners(&projects, Path::new(cwd))
                .iter()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(all("/a/ox/docs/x"), ["docs", "ox"]);
        assert_eq!(all("/a/ox/src"), ["ox"]);
        assert!(all("/elsewhere").is_empty());
    }

    #[test]
    fn checkouts_outside_every_project_are_unassigned() {
        let projects = [project("ox", &["/a/ox"])];
        let checkouts: Vec<_> = ["/a/ox", "/a/ox/sub", "/a/ox-scratch", "/tmp/x"]
            .into_iter()
            .map(|p| ProjectCheckout {
                path: p.into(),
                repository: None,
            })
            .collect();
        let left: Vec<_> = unassigned(&projects, &checkouts)
            .map(|c| c.path.to_str().unwrap())
            .collect();
        assert_eq!(left, ["/a/ox-scratch", "/tmp/x"]);
    }

    #[test]
    fn nesting_is_allowed_and_a_shared_folder_is_not() {
        assert_eq!(
            validate(&[project("a", &["/w/ox"]), project("b", &["/w/ox/docs"])]),
            Ok(())
        );
        assert_eq!(
            validate(&[project("a", &["/w/ox"]), project("b", &["/w/x", "/w/ox"])]),
            Err("/w/ox already belongs to a. A folder can be in one project only.".into())
        );
        assert_eq!(
            validate(&[project("a", &["/w/ox", "/w/ox"])]),
            Err("/w/ox is listed twice in a.".into())
        );
        assert_eq!(
            validate(&[project("a", &[])]),
            Err("a needs at least one folder.".into())
        );
        assert_eq!(
            validate(&[project("a", &["w/ox"])]),
            Err("w/ox is not an absolute path on this host.".into())
        );
        assert!(validate(&[project("a", &["/x"]), project("a", &["/y"])]).is_err());
        let mut blank = project("a", &["/x"]);
        blank.name = "  ".into();
        assert_eq!(validate(&[blank]), Err("Give the project a name.".into()));
    }

    #[test]
    fn routes_read_as_typed_and_print_back() {
        for text in [
            "codex",
            "claude",
            "agy",
            "codex:gpt-5",
            "claude:sonnet",
            "opencode:provider/model",
        ] {
            assert_eq!(route_text(&parse_route(text).unwrap()), text);
        }
        assert_eq!(parse_route("antigravity"), parse_route("agy"));
        assert!(parse_route("antigravity:x").is_err());
        assert!(parse_route("opencode").is_err());
        assert!(parse_route("codex:").is_err());
        assert!(parse_route("opencode:").is_err());
        let mut w = ProjectWorkers {
            allowed_routes: Some(vec![
                crate::runtime::Runtime::Antigravity.route(None),
                crate::runtime::Runtime::OpenCode.route(Some("m".into())),
            ]),
            ..Default::default()
        };
        assert_eq!(validate_workers(&w), Ok(()));
        w.allowed_routes = Some(vec![
            crate::runtime::Runtime::Antigravity.route(Some("m".into())),
        ]);
        assert!(validate_workers(&w).is_err());
        w.allowed_routes = Some(vec![crate::runtime::Runtime::OpenCode.route(None)]);
        assert!(validate_workers(&w).is_err());
        w.allowed_routes = None;
        w.placement = Some(crate::host_protocol::ProjectPlacement {
            named: [("default".to_string(), "x".to_string())].into(),
            ..Default::default()
        });
        assert!(validate_workers(&w).is_err());
    }

    #[test]
    fn names_and_lookup() {
        assert_eq!(folder_name(Path::new("/w/ox/")), "ox");
        assert_eq!(folder_name(Path::new("/")), "/");
        assert_eq!(folder_name(Path::new("/w/a\nb")), "a b");
        assert_eq!(folder_name(Path::new("/w/\n")), "/w/");
        assert!(name(&folder_name(Path::new("/w/\t\r"))).is_ok());
        assert_eq!(name("  OX  "), Ok("OX".into()));
        assert!(name("a\nb").is_err());
        let mut projects = vec![project("p1", &["/a"]), project("p2", &["/b"])];
        projects[0].name = "OX".into();
        projects[1].name = "ox".into();
        assert_eq!(find(&projects, "p2").unwrap().id, "p2");
        assert_eq!(find(&projects, "OX").unwrap().id, "p1");
        assert_eq!(
            find(&projects, "Ox").unwrap_err(),
            "More than one project is called Ox. Use its id: p1, p2."
        );
        assert_eq!(
            find(&projects, "nope").unwrap_err(),
            "No project is called nope."
        );
    }
}
