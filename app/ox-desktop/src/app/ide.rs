//! Device-local external editor preference and paired-host SSH alias mappings.
use crate::platform::ide::{ExternalEditor, validate_ssh_host};
use gpui::{App, AppContext as _, Global};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io, path::PathBuf};

const FILE: &str = "ide.json";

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
    let written = settings.clone();
    cx.set_global(settings);
    cx.background_spawn(async move { save(&written) })
}
