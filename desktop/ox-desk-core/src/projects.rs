//! Rules for projects defined on a host, shared by the host and its clients.
use crate::host_protocol::{Project, ProjectCheckout};
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
};

/// Whether `path` is `folder` or inside it. Compares whole path components, so
/// `/a/ox-background` is not inside `/a/ox`. Neither path is resolved on disk.
pub fn contains(folder: &Path, path: &Path) -> bool {
    let normal = |p: &Path| -> Vec<Component<'_>> {
        p.components()
            .filter(|c| !matches!(c, Component::CurDir))
            .collect()
    };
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

/// Checkouts outside every project folder, which a client lists as unassigned folders.
pub fn unassigned<'a>(
    projects: &'a [Project],
    checkouts: &'a [ProjectCheckout],
) -> impl Iterator<Item = &'a ProjectCheckout> + 'a {
    checkouts
        .iter()
        .filter(move |c| owner(projects, &c.path).is_none())
}

/// The name a project made from one folder gets: the folder's last component.
pub fn folder_name(folder: &Path) -> String {
    folder
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| folder.display().to_string())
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

    fn project(id: &str, folders: &[&str]) -> Project {
        Project {
            id: id.into(),
            name: id.into(),
            repository: None,
            repository_id: None,
            folders: folders.iter().map(PathBuf::from).collect(),
            pinned_at: None,
            workers: None,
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
    fn names_and_lookup() {
        assert_eq!(folder_name(Path::new("/w/ox/")), "ox");
        assert_eq!(folder_name(Path::new("/")), "/");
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
