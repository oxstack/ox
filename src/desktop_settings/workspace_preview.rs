use super::{REGISTRY, document};
use crate::{
    provider::{MAX_CONFIG_BYTES, RelayError},
    settings_protocol::workspace_preview::{KEY, Status, environment_enabled},
    setup,
};
use std::path::Path;
use toml_edit::{DocumentMut, Item, Table};

pub(super) fn apply(home: &Path, enabled: Option<bool>) -> Result<Status, RelayError> {
    // All config writers use this lock. Read the latest document inside the lock
    // so this single-field edit also preserves other operators' changes.
    let _lock = enabled.map(|_| setup::lock_config(home)).transpose()?;
    let raw = document(home, REGISTRY)?.text;
    let mut doc: DocumentMut = raw
        .parse()
        .map_err(|_| "Invalid codeox.toml on this host.")?;
    let host = doc
        .get("host")
        .map(|item| item.as_table_like().ok_or("Expected [host] to be a table."))
        .transpose()?;
    let configured = host
        .and_then(|t| t.get(KEY))
        .map(|v| {
            v.as_bool()
                .ok_or("Expected allow_outside_workspace_preview to be a boolean.")
        })
        .transpose()?
        .unwrap_or(false);
    if let Some(enabled) = enabled.filter(|enabled| *enabled != configured) {
        let host = doc
            .entry("host")
            .or_insert_with(|| Item::Table(Table::new()))
            .as_table_like_mut()
            .expect("validated table");
        let mut value = toml_edit::Value::from(enabled);
        if let Some(previous) = host.get_mut(KEY).and_then(Item::as_value_mut) {
            *value.decor_mut() = previous.decor().clone();
            *previous = value;
        } else {
            host.insert(KEY, Item::Value(value));
        }
        let updated = doc.to_string();
        if updated.len() as u64 > MAX_CONFIG_BYTES {
            return Err("The settings file exceeds the 1 MiB limit.".into());
        }
        setup::write_config_atomic(&home.join(REGISTRY), &updated)?;
    }
    Ok(Status {
        configured: enabled.unwrap_or(configured),
        environment: environment_enabled(),
    })
}
