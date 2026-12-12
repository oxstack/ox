//! The device-local choices of the sidebar's All hosts overview.
//!
//! They live in their own file in the Desktop state directory, not in
//! `preferences.json`: that file belongs to the host on this computer and
//! paired clients read and write it. A write keeps every field this release
//! does not know, so a newer release's choices survive an older one saving.
use gpui::{App, AppContext as _, Global, Task};
use ox_desk_core::overview::{IDLE_ROWS, IDLE_WINDOWS, Limits};
use serde_json::{Map, Value};
use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    sync::{Condvar, Mutex},
};

pub(crate) const FILE: &str = "all-hosts.json";
/// The key of the host on this computer in the excluded set.
const LOCAL: &str = "local";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Settings {
    /// The sidebar shows the All hosts overview instead of the active host's Home.
    pub all_hosts: bool,
    /// Hosts left out of the overview. A host paired later is included.
    pub excluded: BTreeSet<String>,
    pub limits: Limits,
}
impl Global for Settings {}

/// The excluded-set key of a host, as the workspace's inventory names it.
pub(crate) fn key(host: &Option<String>) -> &str {
    host.as_deref().unwrap_or(LOCAL)
}

impl Settings {
    pub(crate) fn includes(&self, host: &Option<String>) -> bool {
        !self.excluded.contains(key(host))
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

    /// Write the `changed` choices into `document`. Every other field keeps
    /// its saved value, including one this release reads as a default: a
    /// window a newer release offers survives a scope toggle here.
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

    /// One line for Settings: the idle window and rows per host.
    pub(crate) fn summary(&self) -> String {
        let window = self.limits.idle_window_label().unwrap_or("24 hours");
        match self.limits.idle_per_host {
            0 => "Needs you and live threads only".into(),
            rows => format!("Up to {rows} recent threads per host from the last {window}"),
        }
    }
}

/// The choices saved at `path`. A missing or unreadable file means the
/// defaults; it is left in place so a save can report what is wrong with it.
pub(crate) fn load_at(path: &Path) -> Settings {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .map_or_else(Settings::default, |value| Settings::from_document(&value))
}

/// Which persisted fields an edit changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Changed {
    scope: bool,
    excluded: bool,
    window: bool,
    rows: bool,
}

impl Changed {
    #[cfg(test)]
    const ALL: Self = Self {
        scope: true,
        excluded: true,
        window: true,
        rows: true,
    };

    fn between(before: &Settings, after: &Settings) -> Self {
        Self {
            scope: before.all_hosts != after.all_hosts,
            excluded: before.excluded != after.excluded,
            window: before.limits.idle_window_secs != after.limits.idle_window_secs,
            rows: before.limits.idle_per_host != after.limits.idle_per_host,
        }
    }
}

/// Save the `changed` fields of `settings` at `path`, keeping every other
/// field as it is saved.
pub(crate) fn save_at(path: &Path, settings: &Settings, changed: Changed) -> io::Result<()> {
    ox_desk_core::state_file::try_update_preference_at(
        path,
        || Value::Object(Map::new()),
        |mut document| {
            let fields = document.as_object_mut().ok_or_else(|| {
                io::Error::other(format!("{} is not a JSON object", path.display()))
            })?;
            settings.merge_into(fields, changed);
            Ok((document, ()))
        },
    )
}

fn path() -> Option<PathBuf> {
    ox_desk_core::desktop_behavior::directory().map(|dir| dir.join(FILE))
}

pub(crate) fn init(cx: &mut App) {
    cx.set_global(path().map_or_else(Settings::default, |path| load_at(&path)));
}

/// Saves run in the order the edits were made. Each writes only its own
/// fields, so every edit has to reach the file, and a later one must land last.
static ISSUED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DONE: Mutex<u64> = Mutex::new(0);
static TURN: Condvar = Condvar::new();

/// Apply an edit at once and save the fields it changed in the background.
/// The task reports the save; the sidebar and Settings already show it.
pub(crate) fn change(cx: &mut App, edit: impl FnOnce(&mut Settings)) -> Task<io::Result<()>> {
    let before = cx.default_global::<Settings>().clone();
    let mut next = before.clone();
    edit(&mut next);
    let changed = Changed::between(&before, &next);
    cx.set_global(next.clone());
    let seq = ISSUED.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    cx.background_spawn(async move {
        let mut done = DONE.lock().unwrap_or_else(|e| e.into_inner());
        while *done + 1 < seq {
            done = TURN.wait(done).unwrap_or_else(|e| e.into_inner());
        }
        let result = if changed == Changed::default() {
            Ok(())
        } else {
            path()
                .ok_or_else(|| io::Error::other("Desktop state directory unavailable"))
                .and_then(|path| save_at(&path, &next, changed))
        };
        *done = seq;
        TURN.notify_all();
        result
    })
}

/// The choices offered in Settings for the idle window and rows per host.
pub(crate) fn idle_windows() -> impl Iterator<Item = (i64, &'static str)> {
    IDLE_WINDOWS.iter().copied()
}
pub(crate) fn idle_rows() -> impl Iterator<Item = (usize, String)> {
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
        assert_eq!(settings, Settings::default());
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
        let saved = Settings {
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
        save_at(&path, &Settings::default(), Changed::ALL).unwrap();
        let document: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(document["future"]["tint"], "amber");
        assert_eq!(load_at(&path), Settings::default());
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
        assert_eq!(load_at(&path), Settings::default());
        assert!(save_at(&path, &Settings::default(), Changed::ALL).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"[1,2");
        std::fs::write(&path, b"[]").unwrap();
        assert!(save_at(&path, &Settings::default(), Changed::ALL).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"[]");
    }

    #[test]
    fn the_settings_summary_names_the_window_and_rows() {
        let mut settings = Settings::default();
        assert_eq!(
            settings.summary(),
            "Up to 3 recent threads per host from the last 24 hours"
        );
        settings.limits.idle_per_host = 0;
        assert_eq!(settings.summary(), "Needs you and live threads only");
        settings.limits = Limits::from_persisted(Some(3600), Some(10));
        assert_eq!(
            settings.summary(),
            "Up to 10 recent threads per host from the last 1 hour"
        );
        let labels: Vec<_> = idle_rows().map(|(_, label)| label).collect();
        assert_eq!(labels, ["None", "3", "5", "10"]);
    }
}
