//! The device-local choices of the All hosts overview, saved as one JSON
//! document. A save writes only the fields an edit changed and keeps every
//! other field as it is saved, so a newer release's fields and values this
//! release does not offer survive an older one saving.
use super::{IDLE_ROWS, IDLE_WINDOWS, Limits};
use serde_json::{Map, Value};
use std::{collections::BTreeSet, io, path::Path};

/// The file name in the client's own state directory.
pub const FILE: &str = "all-hosts.json";
/// The key of the host on this device in the excluded set.
pub const LOCAL: &str = "local";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choices {
    /// The sidebar shows the All hosts overview instead of the active host's Home.
    pub all_hosts: bool,
    /// Hosts left out of the overview. A host paired later is included.
    pub excluded: BTreeSet<String>,
    pub limits: Limits,
}

/// Which saved fields an edit changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Changed {
    pub scope: bool,
    pub excluded: bool,
    pub window: bool,
    pub rows: bool,
}

impl Changed {
    pub const ALL: Self = Self {
        scope: true,
        excluded: true,
        window: true,
        rows: true,
    };

    pub fn between(before: &Choices, after: &Choices) -> Self {
        Self {
            scope: before.all_hosts != after.all_hosts,
            excluded: before.excluded != after.excluded,
            window: before.limits.idle_window_secs != after.limits.idle_window_secs,
            rows: before.limits.idle_per_host != after.limits.idle_per_host,
        }
    }

    pub fn any(self) -> bool {
        self != Self::default()
    }
}

impl Choices {
    /// The excluded-set key of a host: its id, or [`LOCAL`] for this device.
    pub fn key(host: &Option<String>) -> &str {
        host.as_deref().unwrap_or(LOCAL)
    }

    pub fn includes(&self, host: &Option<String>) -> bool {
        !self.excluded.contains(Self::key(host))
    }

    fn from_document(value: &Value) -> Self {
        let excluded = value["excluded_hosts"]
            .as_array()
            .map(|hosts| {
                hosts
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        Self {
            all_hosts: value["scope"].as_str() == Some("all"),
            excluded,
            limits: Limits::from_persisted(
                value["idle_window_secs"].as_i64(),
                value["idle_rows"].as_i64(),
            ),
        }
    }

    fn merge_into(&self, document: &mut Map<String, Value>, changed: Changed) {
        if changed.scope {
            document.insert(
                "scope".into(),
                Value::from(if self.all_hosts { "all" } else { "host" }),
            );
        }
        if changed.excluded {
            document.insert(
                "excluded_hosts".into(),
                Value::from(self.excluded.iter().cloned().collect::<Vec<_>>()),
            );
        }
        if changed.window {
            document.insert(
                "idle_window_secs".into(),
                Value::from(self.limits.idle_window_secs),
            );
        }
        if changed.rows {
            document.insert(
                "idle_rows".into(),
                Value::from(self.limits.idle_per_host as u64),
            );
        }
    }
}

/// The choices saved at `path`. A missing or unreadable file means the
/// defaults; it is left in place so a save can report what is wrong with it.
pub fn load_at(path: &Path) -> Choices {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .map_or_else(Choices::default, |value| Choices::from_document(&value))
}

/// Save the `changed` fields of `choices` at `path`, keeping every other
/// field as it is saved. An unreadable file is an error and is not replaced.
pub fn save_at(path: &Path, choices: &Choices, changed: Changed) -> io::Result<()> {
    crate::state_file::try_update_preference_at(
        path,
        || Value::Object(Map::new()),
        |mut document| {
            let fields = document.as_object_mut().ok_or_else(|| {
                io::Error::other(format!("{} is not a JSON object", path.display()))
            })?;
            choices.merge_into(fields, changed);
            Ok((document, ()))
        },
    )
}

/// The idle windows offered in Settings, in seconds with their label.
pub fn idle_windows() -> impl Iterator<Item = (i64, &'static str)> {
    IDLE_WINDOWS.iter().copied()
}

/// The idle rows per host offered in Settings, with their label.
pub fn idle_rows() -> impl Iterator<Item = (usize, String)> {
    IDLE_ROWS.iter().map(|&rows| {
        (
            rows,
            if rows == 0 {
                "None".to_owned()
            } else {
                rows.to_string()
            },
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_missing_file_means_this_host_every_host_and_the_shared_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let settings = load_at(&path);
        assert_eq!(settings, Choices::default());
        assert!(!settings.all_hosts);
        assert!(settings.includes(&None) && settings.includes(&Some("new-host".into())));
        assert_eq!(settings.limits, Limits::default());
        assert!(!path.exists());
    }

    #[test]
    fn choices_round_trip_and_keep_fields_a_newer_release_wrote() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        std::fs::write(
            &path,
            r#"{"scope":"host","pinned_hosts":["studio"],"future":{"tint":"amber"}}"#,
        )
        .unwrap();
        let saved = Choices {
            all_hosts: true,
            excluded: BTreeSet::from(["studio".to_owned(), LOCAL.to_owned()]),
            limits: Limits {
                idle_window_secs: 7 * 24 * 3600,
                idle_per_host: 10,
            },
        };
        save_at(&path, &saved, Changed::ALL).unwrap();
        assert_eq!(load_at(&path), saved);
        assert!(!saved.includes(&None));
        assert!(!saved.includes(&Some("studio".into())));
        assert!(saved.includes(&Some("laptop".into())));
        let document: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(document["future"]["tint"], "amber");
        assert_eq!(document["pinned_hosts"][0], "studio");
        assert_eq!(document["scope"], "all");
        // Back to This host and every host: the unknown fields are still there.
        save_at(&path, &Choices::default(), Changed::ALL).unwrap();
        let document: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(document["future"]["tint"], "amber");
        assert_eq!(load_at(&path), Choices::default());
    }

    #[test]
    fn unknown_or_malformed_values_fall_back_one_by_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        std::fs::write(
            &path,
            r#"{"scope":"everything","excluded_hosts":["a",7,null,"b"],"idle_window_secs":12,"idle_rows":5}"#,
        )
        .unwrap();
        let settings = load_at(&path);
        assert!(!settings.all_hosts);
        assert_eq!(
            settings.excluded,
            BTreeSet::from(["a".to_owned(), "b".to_owned()])
        );
        assert_eq!(
            settings.limits.idle_window_secs,
            Limits::default().idle_window_secs
        );
        assert_eq!(settings.limits.idle_per_host, 5);
        std::fs::write(&path, r#"{"excluded_hosts":"a"}"#).unwrap();
        assert!(load_at(&path).excluded.is_empty());
    }

    #[test]
    fn a_scope_toggle_writes_the_scope_and_keeps_values_this_release_does_not_offer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        std::fs::write(
            &path,
            r#"{"scope":"host","idle_window_secs":12345,"idle_rows":7,"excluded_hosts":["studio"]}"#,
        )
        .unwrap();
        let before = load_at(&path);
        // This release reads the window and rows it does not offer as defaults.
        assert_eq!(before.limits, Limits::default());
        let mut after = before.clone();
        after.all_hosts = true;
        let changed = Changed::between(&before, &after);
        assert_eq!(
            changed,
            Changed {
                scope: true,
                ..Changed::default()
            }
        );
        save_at(&path, &after, changed).unwrap();
        let document: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(document["scope"], "all");
        assert_eq!(document["idle_window_secs"], 12345);
        assert_eq!(document["idle_rows"], 7);
        assert_eq!(document["excluded_hosts"][0], "studio");
        // Choosing rows writes the rows and still keeps the window.
        let mut rows = after.clone();
        rows.limits.idle_per_host = 5;
        save_at(&path, &rows, Changed::between(&after, &rows)).unwrap();
        let document: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(document["idle_rows"], 5);
        assert_eq!(document["idle_window_secs"], 12345);
    }

    #[test]
    fn an_unreadable_file_is_reported_and_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        std::fs::write(&path, b"[1,2").unwrap();
        assert_eq!(load_at(&path), Choices::default());
        assert!(save_at(&path, &Choices::default(), Changed::ALL).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"[1,2");
        std::fs::write(&path, b"[]").unwrap();
        assert!(save_at(&path, &Choices::default(), Changed::ALL).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"[]");
    }

    #[test]
    fn labels_name_every_offered_choice() {
        let labels: Vec<_> = idle_rows().map(|(_, label)| label).collect();
        assert_eq!(labels, ["None", "3", "5", "10"]);
        assert_eq!(idle_windows().count(), IDLE_WINDOWS.len());
    }
}
