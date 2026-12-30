//! Device-local external editor preference and paired-host SSH alias mappings.
use crate::platform::ide::{ExternalEditor, validate_ssh_host};
use gpui::{App, AppContext as _, Global};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io,
    path::PathBuf,
    sync::{Mutex, OnceLock},
};

const FILE: &str = "ide.json";

#[derive(Default)]
struct SequencedSaver {
    latest: Mutex<Option<(u64, Settings)>>,
    written_seq: Mutex<u64>,
    next_seq: std::sync::atomic::AtomicU64,
}

impl SequencedSaver {
    fn schedule(&self, settings: Settings) -> u64 {
        let seq = self
            .next_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        let mut latest = self.latest.lock().unwrap_or_else(|p| p.into_inner());
        *latest = Some((seq, settings));
        seq
    }

    fn flush(
        &self,
        seq: u64,
        write_fn: impl FnOnce(&Settings) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut written_guard = self.written_seq.lock().unwrap_or_else(|p| p.into_inner());
        let current = {
            let latest = self.latest.lock().unwrap_or_else(|p| p.into_inner());
            latest.clone()
        };
        let Some((latest_seq, target)) = current else {
            return Ok(());
        };
        if *written_guard >= latest_seq || *written_guard >= seq && latest_seq == *written_guard {
            return Ok(());
        }
        write_fn(&target)?;
        *written_guard = latest_seq;
        Ok(())
    }
}

fn saver() -> &'static SequencedSaver {
    static SAVER: OnceLock<SequencedSaver> = OnceLock::new();
    SAVER.get_or_init(SequencedSaver::default)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Settings {
    #[serde(default)]
    pub editor: ExternalEditor,
    /// Optional SSH host alias (e.g. `devbox` or `ubuntu@10.0.0.5`) keyed by paired `SavedHost.id`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ssh_aliases: BTreeMap<String, String>,
}

impl Global for Settings {}

impl Settings {
    pub(crate) fn ssh_alias(&self, host_id: &str) -> Option<&str> {
        self.ssh_aliases
            .get(host_id)
            .map(String::as_str)
            .and_then(|raw| validate_ssh_host(raw).ok())
    }

    pub(crate) fn set_ssh_alias(
        &mut self,
        host_id: &str,
        alias: Option<&str>,
    ) -> Result<(), &'static str> {
        match alias.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => {
                let clean = validate_ssh_host(raw)?;
                self.ssh_aliases
                    .insert(host_id.to_owned(), clean.to_owned());
            }
            None => {
                self.ssh_aliases.remove(host_id);
            }
        }
        Ok(())
    }
}

fn path() -> Option<PathBuf> {
    Some(ox_desk_core::desktop_behavior::directory()?.join(FILE))
}

pub(crate) fn load() -> Settings {
    crate::workspace_state::read_preference(FILE).unwrap_or_default()
}

pub(crate) fn save(settings: &Settings) -> io::Result<()> {
    let path = path().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "Desktop state directory is unavailable",
        )
    })?;
    ox_desk_core::state_file::write_json(&path, settings)
}

pub(crate) fn init(cx: &mut App) {
    cx.set_global(load());
}

pub(crate) fn current(cx: &App) -> Settings {
    cx.try_global::<Settings>().cloned().unwrap_or_default()
}

pub(crate) fn change(cx: &mut App, edit: impl FnOnce(&mut Settings)) -> gpui::Task<io::Result<()>> {
    let mut settings = current(cx);
    edit(&mut settings);
    let seq = saver().schedule(settings.clone());
    cx.set_global(settings);
    cx.background_spawn(async move { saver().flush(seq, save) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    #[test]
    fn sequenced_saver_never_overwrites_newer_settings_when_older_task_runs_late() {
        let queue = Arc::new(SequencedSaver::default());
        let persisted: Arc<Mutex<Vec<ExternalEditor>>> = Arc::new(Mutex::new(Vec::new()));

        let first = Settings {
            editor: ExternalEditor::Zed,
            ..Default::default()
        };
        let second = Settings {
            editor: ExternalEditor::VsCode,
            ..Default::default()
        };
        let seq1 = queue.schedule(first);
        let seq2 = queue.schedule(second);

        let barrier = Arc::new(Barrier::new(2));
        let q2 = queue.clone();
        let p2 = persisted.clone();
        let b2 = barrier.clone();
        let t2 = std::thread::spawn(move || {
            q2.flush(seq2, |s| {
                p2.lock().unwrap().push(s.editor);
                Ok(())
            })
            .unwrap();
            b2.wait();
        });

        let q1 = queue.clone();
        let p1 = persisted.clone();
        let b1 = barrier;
        let t1 = std::thread::spawn(move || {
            // Force task 1 (older revision) to flush strictly AFTER task 2 completed.
            b1.wait();
            q1.flush(seq1, |s| {
                p1.lock().unwrap().push(s.editor);
                Ok(())
            })
            .unwrap();
        });

        t2.join().unwrap();
        t1.join().unwrap();

        let history = persisted.lock().unwrap().clone();
        assert_eq!(history, vec![ExternalEditor::VsCode]);
    }
}
