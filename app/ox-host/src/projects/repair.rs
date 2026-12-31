//! Makes an unreadable `projects.json` usable again without losing what can be kept.
//!
//! The unreadable file is copied to `projects.json.broken-<unix ms>` first and never
//! touched again. Every project with a name or id and at least one absolute folder is
//! kept; a field that cannot be read is dropped alone, and each drop is reported.
use super::{Current, FILE, OnDisk, Saved, Stored, VERSION, legacy, load, parse};
use ox_desk_core::{
    host_protocol::{Project, ProjectWorkers, SessionStart},
    projects as rules,
    runtime::Route,
    state_file::write_json,
};
use serde_json::{Map, Value};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

/// Repairs the projects file in `dir`. A file OX can read and use is left as it is and
/// no notes are returned. Otherwise returns the saved projects and a sentence for each
/// change.
pub(crate) fn repair(dir: &Path) -> io::Result<Saved> {
    let path = dir.join(FILE);
    fs::create_dir_all(dir)?;
    // The same lock every edit takes, so no edit runs between the read and the write.
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let unchanged = |dir: &Path| {
        load(dir).map(|s| Saved {
            changed: None,
            projects: s.projects,
            notes: Vec::new(),
            revision: s.revision,
            new_thread_route: s.new_thread_route,
        })
    };
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return unchanged(dir),
        Err(e) => return Err(e),
    };
    if parse(&path, &bytes, false).is_ok() {
        return unchanged(dir);
    }
    let backup = keep(dir, &bytes)?;
    let mut notes = vec![format!(
        "OX kept the unreadable projects file as {}.",
        backup.display()
    )];
    let mut current = salvage(&bytes, &mut notes, || {
        uuid::Uuid::new_v4().simple().to_string()
    });
    // Later than any revision a client could have seen of the old file. Clients drop
    // a listing older than one they hold, so when the old revision cannot be read the
    // new one is the time in milliseconds, which no count of edits reaches.
    current.revision = match serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|v| v.get("revision").and_then(Value::as_u64))
    {
        Some(old) => old.saturating_add(1),
        None => std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_millis() as u64),
    };
    let projects = current.projects.iter().map(|s| s.project.clone()).collect();
    let revision = current.revision;
    let new_thread_route = current.new_thread_route.clone();
    write_json(&path, &OnDisk::Current(current))?;
    drop(lock);
    Ok(Saved {
        changed: None,
        projects,
        notes,
        revision,
        new_thread_route,
    })
}

/// Writes `bytes` to a new `projects.json.broken-<ms>`, never over an existing file.
fn keep(dir: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let mut ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    loop {
        let backup = dir.join(format!("{FILE}.broken-{ms}"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&backup)
        {
            Ok(mut file) => {
                file.write_all(bytes)?;
                file.sync_all()?;
                return Ok(backup);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => ms += 1,
            Err(e) => return Err(e),
        }
    }
}

/// Everything recoverable from `bytes`, with a note for each part dropped.
pub(super) fn salvage(
    bytes: &[u8],
    notes: &mut Vec<String>,
    mut new_id: impl FnMut() -> String,
) -> Current {
    let mut current = Current {
        version: VERSION,
        revision: 0,
        projects: Vec::new(),
        new_thread_route: None,
        extra: Map::new(),
    };
    let value: Value = match serde_json::from_slice(bytes) {
        Ok(v) => v,
        Err(_) => {
            notes.push(
                "The file was not JSON, so no project could be recovered. Projects start empty."
                    .into(),
            );
            return current;
        }
    };
    let entries = match value {
        Value::Array(paths) => {
            // The list of paths earlier hosts wrote.
            for path in paths {
                match path.as_str().map(PathBuf::from) {
                    Some(p) if p.is_absolute() => current.projects.push(Stored {
                        project: legacy(p, false),
                        extra: Map::new(),
                    }),
                    _ => notes.push(format!(
                        "Removed {path}, which is not an absolute folder path."
                    )),
                }
            }
            return finish(current, notes, &mut new_id);
        }
        Value::Object(mut top) => {
            let projects = top.remove("projects");
            top.remove("version");
            top.remove("revision");
            current.new_thread_route = top
                .remove("new_thread_route")
                .and_then(|route| thread_route(route, notes));
            current.extra = top;
            match projects {
                Some(Value::Array(list)) => list,
                None => Vec::new(),
                Some(_) => {
                    notes.push(
                        "The file's project list was not a list, so no project could be recovered."
                            .into(),
                    );
                    Vec::new()
                }
            }
        }
        _ => {
            notes.push(
                "The file did not hold a project list, so no project could be recovered.".into(),
            );
            return current;
        }
    };
    for (n, entry) in entries.into_iter().enumerate() {
        if let Some(stored) = project(n + 1, entry, notes, &mut new_id) {
            current.projects.push(stored);
        }
    }
    finish(current, notes, &mut new_id)
}

/// One project entry, or None when it has no name, id or usable folder.
fn project(
    n: usize,
    entry: Value,
    notes: &mut Vec<String>,
    new_id: &mut impl FnMut() -> String,
) -> Option<Stored> {
    let Value::Object(mut fields) = entry else {
        notes.push(format!("Removed entry {n}, which is not a project."));
        return None;
    };
    let text = |v: Option<Value>| match v {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s),
        _ => None,
    };
    let id = text(fields.remove("id"));
    let saved_name = text(fields.remove("name"));
    let name = saved_name.as_deref().and_then(|n| rules::name(n).ok());
    let label = name
        .clone()
        .or_else(|| id.clone())
        .unwrap_or_else(|| format!("Entry {n}"));
    let folders: Vec<PathBuf> = match fields.remove("folders") {
        Some(Value::Array(list)) => list
            .into_iter()
            .filter_map(|f| f.as_str().map(PathBuf::from))
            .filter(|f| f.is_absolute())
            .collect(),
        _ => Vec::new(),
    };
    let folders = rules::dedup_folders(folders);
    if folders.is_empty() || (name.is_none() && id.is_none()) {
        notes.push(format!(
            "{label}: removed the project, it has no {}.",
            if folders.is_empty() {
                "absolute folder"
            } else {
                "name or id"
            }
        ));
        return None;
    }
    let name = name.unwrap_or_else(|| {
        let named = rules::folder_name(&folders[0]);
        if let Some(saved) = &saved_name {
            notes.push(format!(
                "{named}: renamed from {saved:?}, which a project name cannot be."
            ));
        }
        named
    });
    let id = id.unwrap_or_else(|| {
        notes.push(format!("{name}: had no id and was given a new one."));
        new_id()
    });
    let mut optional = |key: &str, what: &str| -> Option<Value> {
        let value = fields.remove(key)?;
        if value.is_null() {
            return None;
        }
        let ok = match key {
            "pinned_at" => value.as_u64().is_some(),
            _ => value.is_string(),
        };
        if ok {
            Some(value)
        } else {
            notes.push(format!(
                "{name}: removed {key}, the saved value {value} is not {what}."
            ));
            None
        }
    };
    let repository = optional("repository", "a repository");
    let repository_id = optional("repository_id", "a repository identity");
    let pinned_at = optional("pinned_at", "a time");
    fields.remove("yolo_grant_folders");
    let new_session = match fields.remove("new_session") {
        None | Some(Value::Null) => None,
        Some(value) => match serde_json::from_value::<SessionStart>(value.clone()) {
            Ok(start) => Some(start),
            Err(_) => {
                notes.push(format!(
                    "{name}: removed new_session, the saved value {value} is not a session start."
                ));
                None
            }
        },
    };
    let workers = fields
        .remove("workers")
        .and_then(|w| workers(&name, w, notes));
    Some(Stored {
        project: Project {
            id,
            name,
            repository: repository.and_then(|v| v.as_str().map(str::to_owned)),
            repository_id: repository_id.and_then(|v| v.as_str().map(str::to_owned)),
            folders,
            pinned_at: pinned_at.and_then(|v| v.as_u64()),
            workers,
            new_session,
            yolo_grant_folders: Vec::new(),
            repo_actions: Vec::new(),
            worktree_hooks: None,
        },
        extra: fields,
    })
}

/// The saved default route for new threads, when it is one a session can open.
fn thread_route(value: Value, notes: &mut Vec<String>) -> Option<Route> {
    if value.is_null() {
        return None;
    }
    let route = serde_json::from_value::<Route>(value.clone())
        .ok()
        .filter(|r| rules::validate_thread_route(r).is_ok());
    if route.is_none() {
        notes.push(format!(
            "Removed the default route for new threads, the saved value {value} is not a route OX can open."
        ));
    }
    route
}

/// What each typed worker rule must be, for the sentence that reports a dropped one.
fn expected(key: &str) -> &'static str {
    match key {
        "placement" => "a set of placement rules",
        "background_placement" => "a named placement rule or off",
        "results" => "branch, ref or direct",
        "result_max_age_days" => "a number of days of at least one",
        "default_route" | "allowed_routes" => "a worker route list OX can use",
        "default_max_minutes" => "a number of minutes from 1 to 10080",
        "max_permission" => "a permission level",
        "max_per_parent" => "a number of workers of at least one",
        "approvals" => "parent or operator",
        "yolo_grant" => "true or false",
        _ => "a value OX can read",
    }
}

/// The typed fields of `ProjectWorkers`.
const KNOWN: [&str; 11] = [
    "placement",
    "background_placement",
    "results",
    "result_max_age_days",
    "default_route",
    "default_max_minutes",
    "allowed_routes",
    "max_permission",
    "max_per_parent",
    "approvals",
    "yolo_grant",
];

/// The worker rules that can be read, one key at a time. Unknown keys are kept.
fn workers(name: &str, value: Value, notes: &mut Vec<String>) -> Option<ProjectWorkers> {
    if value.is_null() {
        return None;
    }
    let Value::Object(map) = value else {
        notes.push(format!(
            "{name}: removed its worker rules, the saved value {value} is not a set of rules."
        ));
        return None;
    };
    let mut kept = Map::new();
    let map: std::collections::BTreeMap<String, Value> = map.into_iter().collect();
    for (key, value) in map {
        if !KNOWN.contains(&key.as_str()) {
            kept.insert(key, value);
            continue;
        }
        let single: Map<String, Value> = [(key.clone(), value.clone())].into_iter().collect();
        let valid = serde_json::from_value::<ProjectWorkers>(Value::Object(single))
            .ok()
            .filter(|w| rules::validate_workers(w).is_ok());
        if valid.is_some() {
            kept.insert(key, value);
        } else {
            notes.push(format!(
                "{name}: removed {key}, the saved value {value} is not {}.",
                expected(&key)
            ));
        }
    }
    let rules: ProjectWorkers = serde_json::from_value(Value::Object(kept)).ok()?;
    (rules != ProjectWorkers::default()).then_some(rules)
}

/// Gives repeated ids new ones and keeps each folder in the first project that lists it.
fn finish(
    mut current: Current,
    notes: &mut Vec<String>,
    new_id: &mut impl FnMut() -> String,
) -> Current {
    let mut ids = BTreeSet::new();
    let mut owned = BTreeSet::new();
    current.projects.retain_mut(|stored| {
        let p = &mut stored.project;
        if !ids.insert(p.id.clone()) {
            p.id = new_id();
            ids.insert(p.id.clone());
            notes.push(format!(
                "{}: shared its id with another project and was given a new one.",
                p.name
            ));
        }
        let before = p.folders.len();
        p.folders.retain(|f| owned.insert(f.clone()));
        if p.folders.len() < before {
            notes.push(format!(
                "{}: removed folders that already belong to another project.",
                p.name
            ));
        }
        if p.folders.is_empty() {
            notes.push(format!(
                "{}: removed the project, it has no folder left.",
                p.name
            ));
            return false;
        }
        true
    });
    // Anything the steps above missed: keep a project only when the set stays valid.
    let mut kept: Vec<Stored> = Vec::new();
    for stored in std::mem::take(&mut current.projects) {
        let mut all: Vec<Project> = kept.iter().map(|s| s.project.clone()).collect();
        all.push(stored.project.clone());
        match rules::validate(&all) {
            Ok(()) => kept.push(stored),
            Err(e) => notes.push(format!(
                "{}: removed the project, {}",
                stored.project.name,
                e.trim_end_matches('.').to_owned() + "."
            )),
        }
    }
    current.projects = kept;
    current
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::read;
    use serde_json::json;

    fn tmp() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap();
        (root, path)
    }
    fn backups(dir: &Path) -> Vec<PathBuf> {
        let mut found: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("projects.json.broken-")
            })
            .collect();
        found.sort();
        found
    }

    #[test]
    fn a_file_that_is_not_json_is_kept_and_replaced_by_an_empty_list() {
        let (_t, dir) = tmp();
        fs::write(dir.join(FILE), b"{\"version\":2,\"projects\":[{").unwrap();
        assert!(read(&dir).is_err());
        let Saved {
            projects,
            notes,
            revision,
            ..
        } = repair(&dir).unwrap();
        assert!(projects.is_empty());
        // The old revision is lost with the file, so the new one must be later than
        // any a client could hold: a client drops a listing older than its own.
        assert!(revision > 1_000_000_000_000, "{revision}");
        assert_eq!(load(&dir).unwrap().revision, revision);
        let [backup] = backups(&dir).try_into().unwrap();
        assert_eq!(
            fs::read(&backup).unwrap(),
            b"{\"version\":2,\"projects\":[{"
        );
        assert_eq!(
            notes,
            [
                format!(
                    "OX kept the unreadable projects file as {}.",
                    backup.display()
                ),
                "The file was not JSON, so no project could be recovered. Projects start empty."
                    .into()
            ]
        );
        assert_eq!(read(&dir).unwrap(), vec![]);
        // Repairing again is a no-op that keeps no second copy.
        let again = repair(&dir).unwrap();
        assert_eq!((again.projects, again.notes), (vec![], vec![]));
        assert_eq!(backups(&dir).len(), 1);
        // The CLI runs the same repair.
        fs::write(dir.join(FILE), b"not json").unwrap();
        super::super::cli(&dir, &["repair".to_owned()]).unwrap();
        assert_eq!(read(&dir).unwrap(), vec![]);
        assert_eq!(backups(&dir).len(), 2);
    }

    #[test]
    fn one_bad_rule_is_dropped_and_the_rest_of_the_project_kept() {
        let (_t, dir) = tmp();
        let original = serde_json::to_vec(&json!({"version": 2, "layout": {"x": 1}, "projects": [{
            "id": "p1", "name": "OX", "folders": ["/w/ox"], "colour": "teal",
            "workers": {"max_permission": "x", "max_per_parent": 2, "default_max_minutes": 0,
                        "future": [1]}
        }]}))
        .unwrap();
        fs::write(dir.join(FILE), &original).unwrap();
        let Saved {
            projects, notes, ..
        } = repair(&dir).unwrap();
        assert_eq!(fs::read(&backups(&dir)[0]).unwrap(), original);
        let p = &projects[0];
        assert_eq!((p.id.as_str(), p.name.as_str()), ("p1", "OX"));
        let w = p.workers.as_ref().unwrap();
        assert_eq!(w.max_per_parent, Some(2));
        assert_eq!((w.max_permission, w.default_max_minutes), (None, None));
        assert_eq!(w.extra["future"], json!([1]));
        assert_eq!(
            notes[1..],
            [
                "OX: removed default_max_minutes, the saved value 0 is not a number of minutes from 1 to 10080.",
                "OX: removed max_permission, the saved value \"x\" is not a permission level.",
            ]
        );
        let saved: Value = serde_json::from_slice(&fs::read(dir.join(FILE)).unwrap()).unwrap();
        assert_eq!(saved["layout"], json!({"x": 1}));
        assert_eq!(saved["projects"][0]["colour"], "teal");
    }

    #[test]
    fn a_malformed_project_among_good_ones_is_the_only_one_dropped() {
        let (_t, dir) = tmp();
        fs::write(
            dir.join(FILE),
            serde_json::to_vec(&json!({"version": 2, "projects": [
                {"id": "a", "name": "A", "folders": ["/w/a"], "pinned_at": 5},
                {"id": "b", "name": "B", "folders": "nope"},
                7,
                {"id": "c", "name": "C", "folders": ["/w/c", "/w/a"], "pinned_at": "soon"},
                {"name": "D", "folders": ["/w/d"]}
            ]}))
            .unwrap(),
        )
        .unwrap();
        let Saved {
            projects, notes, ..
        } = repair(&dir).unwrap();
        let names: Vec<_> = projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["A", "C", "D"]);
        assert_eq!(projects[0].pinned_at, Some(5));
        assert_eq!(projects[1].folders, [PathBuf::from("/w/c")]);
        assert_eq!(projects[1].pinned_at, None);
        assert!(!projects[2].id.is_empty());
        assert_eq!(
            notes[1..],
            [
                "B: removed the project, it has no absolute folder.",
                "Removed entry 3, which is not a project.",
                "C: removed pinned_at, the saved value \"soon\" is not a time.",
                "D: had no id and was given a new one.",
                "C: removed folders that already belong to another project.",
            ]
        );
    }

    #[test]
    fn a_readable_file_is_left_as_it_is() {
        let (_t, dir) = tmp();
        let none = repair(&dir).unwrap();
        assert_eq!(
            (none.projects, none.notes, none.revision),
            (vec![], vec![], 0),
            "no file"
        );
        let text = br#"{"version":2,"projects":[{"id":"a","name":"A","folders":["/w/a"]}]}"#;
        fs::write(dir.join(FILE), text).unwrap();
        let Saved {
            projects, notes, ..
        } = repair(&dir).unwrap();
        assert_eq!((projects.len(), notes.len()), (1, 0));
        assert_eq!(fs::read(dir.join(FILE)).unwrap(), text);
        assert!(backups(&dir).is_empty());
    }

    #[test]
    fn a_file_that_parses_but_breaks_a_project_rule_is_repaired() {
        let (_t, dir) = tmp();
        let original = serde_json::to_vec(&json!({"version": 2, "revision": 4, "projects": [
            {"id": "a", "name": "A", "folders": ["/w/a"]},
            {"id": "b", "name": "bad\nname", "folders": ["/w/b"]},
            {"id": "a", "name": "C", "folders": ["/w/c"]}
        ]}))
        .unwrap();
        fs::write(dir.join(FILE), &original).unwrap();
        let message = read(&dir).unwrap_err().to_string();
        assert!(message.starts_with("OX cannot use "), "{message}");
        let saved = repair(&dir).unwrap();
        assert_eq!(saved.revision, 5);
        assert_eq!(fs::read(&backups(&dir)[0]).unwrap(), original);
        let names: Vec<_> = saved.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["A", "b", "C"]);
        assert_ne!(saved.projects[2].id, "a");
        assert_eq!(
            saved.notes[1..],
            [
                "b: renamed from \"bad\\nname\", which a project name cannot be.",
                "C: shared its id with another project and was given a new one.",
            ]
        );
        assert_eq!(read(&dir).unwrap(), saved.projects);
    }

    #[test]
    fn a_worker_rule_the_edit_path_would_refuse_is_reported_and_repaired() {
        let (_t, dir) = tmp();
        let original = serde_json::to_vec(&json!({"version": 2, "revision": 1, "projects": [
            {"id": "a", "name": "A", "folders": ["/w/a"],
             "workers": {"default_max_minutes": 0, "max_per_parent": 2}}
        ]}))
        .unwrap();
        fs::write(dir.join(FILE), &original).unwrap();
        let message = read(&dir).unwrap_err().to_string();
        assert!(message.starts_with("OX cannot use "), "{message}");
        let saved = repair(&dir).unwrap();
        assert_eq!(fs::read(&backups(&dir)[0]).unwrap(), original);
        let rules = saved.projects[0].workers.as_ref().unwrap();
        assert_eq!(rules.default_max_minutes, None);
        assert_eq!(rules.max_per_parent, Some(2));
        assert!(
            saved
                .notes
                .iter()
                .any(|n| n.starts_with("A: removed default_max_minutes,")),
            "{:?}",
            saved.notes
        );
        assert_eq!(read(&dir).unwrap(), saved.projects);
    }

    #[test]
    fn repair_keeps_a_usable_new_thread_route_and_drops_another_with_a_note() {
        let (_t, dir) = tmp();
        let route = json!({"runtime": "claude", "billing": {"api": "fixture/demo"}});
        // A broken project elsewhere in the file: the route survives the repair.
        fs::write(
            dir.join(FILE),
            serde_json::to_vec(
                &json!({"version": 2, "revision": 2, "new_thread_route": route,
                "projects": [{"id": "a", "name": "A", "folders": "nope"}]}),
            )
            .unwrap(),
        )
        .unwrap();
        let saved = repair(&dir).unwrap();
        let expected: Route = serde_json::from_value(route).unwrap();
        assert_eq!(saved.new_thread_route.as_ref(), Some(&expected));
        assert_eq!(load(&dir).unwrap().new_thread_route, Some(expected));
        assert!(
            !saved.notes.iter().any(|n| n.contains("new threads")),
            "{:?}",
            saved.notes
        );

        // A route no client could ever open is dropped with a note like any other
        // unusable value.
        for bad in [
            json!({"runtime": "antigravity", "billing": {"api": "x"}}),
            json!({"runtime": "opencode", "billing": "subscription"}),
            json!("codex"),
        ] {
            fs::write(
                dir.join(FILE),
                serde_json::to_vec(&json!({"version": 2, "projects": [], "new_thread_route": bad}))
                    .unwrap(),
            )
            .unwrap();
            assert!(read(&dir).is_err(), "{bad}");
            let saved = repair(&dir).unwrap();
            assert_eq!(saved.new_thread_route, None);
            assert_eq!(
                saved.notes[1..],
                [format!(
                    "Removed the default route for new threads, the saved value {bad} is not a route OX can open."
                )]
            );
            let raw: Value = serde_json::from_slice(&fs::read(dir.join(FILE)).unwrap()).unwrap();
            assert!(
                raw.get("new_thread_route").is_none(),
                "not kept as an unknown field"
            );
            assert_eq!(load(&dir).unwrap().new_thread_route, None);
        }
    }

    #[test]
    fn a_backup_never_overwrites_an_earlier_one() {
        let (_t, dir) = tmp();
        let first = keep(&dir, b"one").unwrap();
        let second = keep(&dir, b"two").unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::read(first).unwrap(), b"one");
        assert_eq!(fs::read(second).unwrap(), b"two");
    }
}
