//! Project rules belong to the parent project, including sessions opened in a Git subdirectory.
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

#[derive(Default)]
pub struct Rule {
    pub host: Option<String>,
    pub os: Option<String>,
}

pub fn document(project: &Path) -> Result<Option<toml_edit::Document<String>>, String> {
    let root = project
        .ancestors()
        .find(|p| p.join(".git").exists())
        .unwrap_or(project);
    let path = project
        .ancestors()
        .take_while(|p| p.starts_with(root))
        .map(|p| p.join("codeox.toml"))
        .find(|p| p.exists())
        .unwrap_or_else(|| project.join("codeox.toml"));
    read_document(&path)
}

pub fn read_document(path: &Path) -> Result<Option<toml_edit::Document<String>>, String> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Cannot read {}: {e}", path.display())),
    };
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err(format!("{} must be a regular file.", path.display()));
    }
    let mut text = String::new();
    file.take(4 * 1024 * 1024 + 1)
        .read_to_string(&mut text)
        .map_err(|e| e.to_string())?;
    if text.len() > 4 * 1024 * 1024 {
        return Err(format!("{} is too large.", path.display()));
    }
    let doc = toml_edit::Document::parse(text)
        .map_err(|_| format!("Invalid TOML in {}.", path.display()))?;
    Ok(Some(doc))
}
pub const RESULT_DEFAULTS: (&str, u32) = ("branch", 30);
pub fn result_settings(
    workers: Option<&toml_edit::Item>,
    defaults: (&'static str, u32),
) -> Result<(&'static str, u32), String> {
    let destination = match workers.and_then(|w| w.get("results")) {
        None => defaults.0,
        Some(item) => match item.as_str() {
            Some("branch") => "branch",
            Some("ref") => "ref",
            // `tailnet` is the earlier name of `direct`.
            Some("direct" | "tailnet") => "direct",
            _ => return Err("workers.results must be branch, ref or direct.".into()),
        },
    };
    let days = workers
        .and_then(|w| w.get("result_max_age_days"))
        .map(|v| {
            v.as_integer()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
                .ok_or("workers.result_max_age_days must be a positive number of days.")
        })
        .transpose()?
        .unwrap_or(defaults.1);
    Ok((destination, days))
}
/// Placement keys that replace the same keys of `[workers.placement]`, such as a
/// project's rules on the session host. Each one present wins over the file.
// The session host builds one from a host project; the standalone gateway has none.
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct Overlay {
    pub default: Option<String>,
    pub os: Option<String>,
    pub named: BTreeMap<String, String>,
}

#[allow(dead_code)]
pub struct NamedPlacements {
    pub destinations: BTreeMap<String, String>,
    pub background: Option<String>,
}

/// Discover the named destinations a launcher can offer. Launches resolve the
/// chosen rule again against the parent project.
#[allow(dead_code)]
pub fn named_rules(
    project: &Path,
    overlay: Option<&Overlay>,
    background_override: Option<&str>,
) -> Result<NamedPlacements, String> {
    let doc = document(project)?;
    let workers = doc.as_ref().and_then(|doc| doc.get("workers"));
    let mut named = BTreeMap::new();
    if let Some(rules) = workers.and_then(|workers| workers.get("placement")) {
        for (name, value) in rules
            .as_table_like()
            .ok_or("[workers.placement] must be a table.")?
            .iter()
        {
            if let Some(host) = value.as_str().filter(|host| !host.trim().is_empty()) {
                named.insert(name.to_owned(), host.to_owned());
            }
        }
    }
    if let Some(overlay) = overlay {
        named.extend(overlay.named.clone());
    }
    named.retain(|name, _| {
        !matches!(name.as_str(), "default" | "os") && !name.trim().is_empty() && name.len() <= 128
    });
    let background = background_override
        .or_else(|| {
            workers
                .and_then(|workers| workers.get("background_placement"))
                .and_then(|value| value.as_str())
        })
        .filter(|name| *name != "off" && named.contains_key(*name))
        .map(str::to_owned);
    Ok(NamedPlacements {
        destinations: named,
        background,
    })
}

// The gateway's lookup. The session host always passes its project's overlay.
#[allow(dead_code)]
pub fn rule(project: &Path, name: Option<&str>) -> Result<Rule, String> {
    rule_with(project, name, None)
}

/// The placement rule `name` (or the default) for `project`: each key from `overlay` when
/// it has one, else from the nearest `codeox.toml`.
pub fn rule_with(
    project: &Path,
    name: Option<&str>,
    overlay: Option<&Overlay>,
) -> Result<Rule, String> {
    let named = name.filter(|n| *n != "default");
    let from_overlay = overlay.and_then(|o| match named {
        Some(n) => o.named.get(n).cloned(),
        None => o.default.clone(),
    });
    let os_overlay = overlay.and_then(|o| o.os.clone());
    let missing = || match named {
        Some(name) => Err(format!(
            "No [workers.placement] rule named {name:?} in {}.",
            project.display()
        )),
        None => Ok(Rule::default()),
    };
    let overlaid = |rule: Rule| Rule {
        host: from_overlay.clone().or(rule.host),
        os: os_overlay.clone().or(rule.os),
    };
    if from_overlay.is_some() && os_overlay.is_some() {
        return Ok(overlaid(Rule::default()));
    }
    let without_file = || {
        if from_overlay.is_some() || named.is_none() {
            Ok(overlaid(Rule::default()))
        } else {
            missing()
        }
    };
    let Some(doc) = document(project)? else {
        return without_file();
    };
    let Some(rules) = doc.get("workers").and_then(|w| w.get("placement")) else {
        return without_file();
    };
    let rules = rules
        .as_table_like()
        .ok_or("[workers.placement] must be a table.")?;
    let setting = |key: &str| {
        rules
            .get(key)
            .map(|v| {
                v.as_str()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| format!("workers.placement.{key} must be a nonempty string."))
            })
            .transpose()
    };
    let host = match &from_overlay {
        Some(_) => None,
        None => setting(name.unwrap_or("default"))?,
    };
    if named.is_some() && host.is_none() && from_overlay.is_none() {
        return missing();
    }
    let os = match &os_overlay {
        Some(_) => None,
        None => setting("os")?,
    };
    Ok(overlaid(Rule { host, os }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn child_directory_uses_nearest_file_inside_its_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let sub = repo.join("src");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir(repo.join(".git")).unwrap();
        std::fs::write(
            tmp.path().join("codeox.toml"),
            "[workers.placement]\ndefault='outer'",
        )
        .unwrap();
        assert!(rule(&sub, None).unwrap().host.is_none());
        std::fs::write(
            repo.join("codeox.toml"),
            "[workers.placement]\ndefault='parent'\nheavy='label:big'\nos='linux'",
        )
        .unwrap();
        assert_eq!(
            rule(&sub, Some("heavy")).unwrap().host.as_deref(),
            Some("label:big")
        );
        assert_eq!(rule(&sub, None).unwrap().os.as_deref(), Some("linux"));
        assert!(rule(&sub, Some("missing")).is_err());
        std::fs::write(
            sub.join("codeox.toml"),
            "[workers.placement]\ndefault='local-build'",
        )
        .unwrap();
        assert_eq!(
            rule(&sub, None).unwrap().host.as_deref(),
            Some("local-build")
        );
    }

    #[test]
    fn an_overlay_replaces_each_key_it_sets() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let overlay = |default: Option<&str>, os: Option<&str>, named: &[(&str, &str)]| Overlay {
            default: default.map(str::to_owned),
            os: os.map(str::to_owned),
            named: named
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        };
        // Without a file, the overlay alone decides.
        let o = overlay(Some("big"), None, &[("gpu", "label:gpu")]);
        assert_eq!(
            named_rules(&repo, Some(&o), None).unwrap().destinations,
            o.named
        );
        let r = rule_with(&repo, None, Some(&o)).unwrap();
        assert_eq!((r.host.as_deref(), r.os), (Some("big"), None));
        let r = rule_with(&repo, Some("gpu"), Some(&o)).unwrap();
        assert_eq!(r.host.as_deref(), Some("label:gpu"));
        assert!(rule_with(&repo, Some("missing"), Some(&o)).is_err());
        assert!(rule_with(&repo, None, None).unwrap().host.is_none());

        std::fs::write(
            repo.join("codeox.toml"),
            "[workers]\nbackground_placement='gpu'\n[workers.placement]\ndefault='file'\nheavy='label:heavy'\nos='linux'",
        )
        .unwrap();
        // The overlay's default wins; the file's os and named rules still apply.
        let r = rule_with(&repo, None, Some(&o)).unwrap();
        assert_eq!(
            (r.host.as_deref(), r.os.as_deref()),
            (Some("big"), Some("linux"))
        );
        let r = rule_with(&repo, Some("heavy"), Some(&o)).unwrap();
        assert_eq!(r.host.as_deref(), Some("label:heavy"));
        let r = rule_with(&repo, Some("gpu"), Some(&o)).unwrap();
        assert_eq!(r.host.as_deref(), Some("label:gpu"));
        let named_override = overlay(None, None, &[("heavy", "server"), ("gpu", "label:gpu")]);
        assert_eq!(
            named_rules(&repo, Some(&named_override), None)
                .unwrap()
                .destinations,
            named_override.named
        );
        let choices = named_rules(&repo, Some(&o), None).unwrap();
        assert_eq!(choices.destinations.len(), 2);
        assert_eq!(choices.background.as_deref(), Some("gpu"));
        assert_eq!(
            named_rules(&repo, Some(&o), Some("off"))
                .unwrap()
                .background,
            None
        );
        assert_eq!(
            named_rules(&repo, Some(&o), Some("heavy"))
                .unwrap()
                .background
                .as_deref(),
            Some("heavy")
        );
        assert_eq!(named_rules(&repo, None, None).unwrap().background, None);
        // An overlay with only os keeps the file's default host.
        let r = rule_with(&repo, None, Some(&overlay(None, Some("macos"), &[]))).unwrap();
        assert_eq!(
            (r.host.as_deref(), r.os.as_deref()),
            (Some("file"), Some("macos"))
        );
        // An empty overlay is the same as none.
        let r = rule_with(&repo, None, Some(&Overlay::default())).unwrap();
        let plain = rule(&repo, None).unwrap();
        assert_eq!((r.host, r.os), (plain.host, plain.os));
    }
}
