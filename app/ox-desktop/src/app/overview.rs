//! The device-local choices of the sidebar's All hosts overview.
//!
//! They live in their own file in the Desktop state directory, not in
//! `preferences.json`: that file belongs to the host on this computer and
//! paired clients read and write it. `ox_desk_core::overview::choices` reads
//! and saves the file, keeping every field this release does not know.
use gpui::{App, AppContext as _, Global, Task};
use ox_desk_core::overview::choices::{self, Changed, Choices};
use std::{
    io,
    ops::{Deref, DerefMut},
    path::PathBuf,
    sync::{Condvar, Mutex},
};

pub(crate) use choices::{idle_rows, idle_windows};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Settings(pub Choices);
impl Global for Settings {}

impl Deref for Settings {
    type Target = Choices;
    fn deref(&self) -> &Choices {
        &self.0
    }
}
impl DerefMut for Settings {
    fn deref_mut(&mut self) -> &mut Choices {
        &mut self.0
    }
}

/// The excluded-set and order key of a host, as the workspace's inventory
/// names it.
pub(crate) fn key(host: &Option<String>) -> &str {
    Choices::key(host)
}

/// `items` in the operator's host order on this device. Without a saved
/// order they keep the order the caller gave.
pub(crate) fn ordered<T>(cx: &App, items: Vec<T>, host: impl Fn(&T) -> &Option<String>) -> Vec<T> {
    match cx.try_global::<Settings>() {
        Some(settings) => settings.ordered(items, host),
        None => items,
    }
}

impl Settings {
    /// One line for Settings: the idle window and rows per host.
    pub(crate) fn summary(&self) -> String {
        let window = self.limits.idle_window_label().unwrap_or("24 hours");
        match self.limits.idle_per_host {
            0 => "Needs you and live threads only".into(),
            rows => format!("Up to {rows} recent threads per host from the last {window}"),
        }
    }
}

fn path() -> Option<PathBuf> {
    ox_desk_core::desktop_behavior::directory().map(|dir| dir.join(choices::FILE))
}

pub(crate) fn init(cx: &mut App) {
    cx.set_global(Settings(
        path().map_or_else(Choices::default, |path| choices::load_at(&path)),
    ));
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
        let result = if changed.any() {
            path()
                .ok_or_else(|| io::Error::other("Desktop state directory unavailable"))
                .and_then(|path| choices::save_at(&path, &next, changed))
        } else {
            Ok(())
        };
        *done = seq;
        TURN.notify_all();
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::overview::Limits;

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
