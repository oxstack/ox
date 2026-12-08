//! Translates the public rows and edits at the OX storage boundary.
use super::*;
use crate::provider::{Vendor, looks_like_credential};
use crate::settings_protocol::model::*;
use toml_edit::{Array, DocumentMut, Item, Table, value};

fn parse(raw: &str) -> Result<DocumentMut, RelayError> {
    raw.parse()
        .map_err(|_| "Could not parse settings. Correct the file and reload.".into())
}
fn private(key: Key, s: &str) -> bool {
    crate::provider::looks_like_credential(s)
        || s == "<existing private value>"
        || matches!(key, Key::BaseUrl | Key::ModelsUrl | Key::ModelCatalogUrl)
            && reqwest::Url::parse(s).map_or(true, |u| {
                !u.username().is_empty()
                    || u.password().is_some()
                    || u.query().is_some()
                    || u.fragment().is_some()
            })
}

fn reviewed_catalog_endpoint(vendor: &Vendor) -> Option<reqwest::Url> {
    // A configured catalog query is private. A query added by OX's
    // discovery_url (such as OpenRouter's text filter) can be shown.
    (!looks_like_credential(&vendor.key)
        && !private(Key::BaseUrl, vendor.base_url.as_str())
        && !private(Key::ModelsUrl, vendor.models_url.as_str()))
    .then(|| crate::discovery_url(vendor, None))
}

/// Provider scalars whose absence must prove the key is unset. A structured
/// value (date, float, table, array) cannot become a typed scalar cell, so it
/// is projected as private instead of omitted.
fn provider_scalar(key: Key) -> bool {
    matches!(
        key,
        Key::MaxOutputTokens
            | Key::MaxTokensField
            | Key::ChatReasoningEffort
            | Key::DeveloperRole
            | Key::IncludeStreamUsage
            | Key::AnthropicVersion
            | Key::AnthropicThinking
            | Key::AnthropicThinkingBudgetTokens
            | Key::OutputConfigEffort
    )
}

fn cell(key: Key, item: &Item) -> Option<Cell> {
    // An editor must distinguish an absent override from one it cannot safely
    // replace. The generic projection below skips non-string array entries.
    if matches!(key, Key::InputModalities | Key::ReasoningEfforts)
        && !item
            .as_array()
            .is_some_and(|array| array.iter().all(|value| value.is_str()))
    {
        return Some(Cell::Private);
    }
    if provider_scalar(key)
        && item.as_str().is_none()
        && item.as_integer().is_none()
        && item.as_bool().is_none()
    {
        return Some(Cell::Private);
    }
    if let Some(s) = item.as_str() {
        Some(if private(key, s) {
            Cell::Private
        } else {
            Cell::Text(s.to_string())
        })
    } else if let Some(n) = item.as_integer() {
        Some(Cell::Integer(n))
    } else if let Some(b) = item.as_bool() {
        Some(Cell::Bool(b))
    } else {
        item.as_array().map(|a| {
            let strings: Vec<_> = a
                .iter()
                .filter_map(|v| v.as_str())
                .map(str::to_owned)
                .collect();
            if strings.iter().any(|s| private(key, s)) {
                Cell::Private
            } else {
                Cell::List(strings)
            }
        })
    }
}
fn values(table: &Table, keys: &[Key]) -> Values {
    keys.iter()
        .filter_map(|&k| Some((k, cell(k, table.get(k.name())?)?)))
        .collect()
}
pub(super) fn registry(raw: &str) -> Result<Registry, RelayError> {
    let doc = parse(raw)?;
    let mut out = Registry::default();
    if let Some(item) = doc.get("providers") {
        for (id, item) in item.as_table().ok_or("Invalid providers table")?.iter() {
            if crate::provider::looks_like_credential(id) {
                return Err("Invalid provider ID".into());
            }
            let p = item.as_table().ok_or("Invalid provider entry")?;
            let models = match p.get("models") {
                None => Vec::new(),
                Some(m) => m
                    .as_array_of_tables()
                    .ok_or("Invalid model table")?
                    .iter()
                    .map(|m| values(m, MODEL_KEYS))
                    .collect(),
            };
            out.providers.push(ProviderRow {
                id: id.into(),
                fields: values(p, PROVIDER_KEYS),
                models,
            });
        }
    }
    if let Some(item) = doc.get("search") {
        out.search = values(
            item.as_table().ok_or("Invalid search settings")?,
            SEARCH_KEYS,
        );
        out.search.entry(Key::Enabled).or_insert(Cell::Bool(true));
    }
    Ok(out)
}

pub(super) fn key_revision(home: &Path) -> Result<String, RelayError> {
    // Hash the canonical store directly, without creating another copy of its credentials.
    struct Hash(ring::digest::Context);
    impl Write for Hash {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.update(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut hash = Hash(ring::digest::Context::new(&ring::digest::SHA256));
    serde_json::to_writer(&mut hash, &SavedKeys::load(home)?)?;
    Ok(hex::encode(hash.0.finish().as_ref()))
}
pub(super) fn read(home: &Path) -> Result<Snapshot, RelayError> {
    let (s, legacy_id) = snapshot(home)?;
    let mut out = Snapshot {
        version: s.version,
        lossless_input_modalities: true,
        lossless_reasoning_levels: true,
        lossless_provider_scalars: true,
        api_provider: s.api_provider,
        chatgpt_account: s.chatgpt_account,
        claude_account: s.claude_account,
        credentials: s.credentials,
        models: s.models,
        ..Snapshot::default()
    };
    for doc in s.documents {
        match doc.id.as_str() {
            REGISTRY => {
                out.revisions.registry = doc.revision;
                let registry = registry(&doc.text);
                if let Ok(config) = crate::provider::CodeoxConfig::load_from_str(&doc.text) {
                    if registry.is_ok() {
                        out.provider_catalog_endpoints = config
                            .vendors
                            .iter()
                            .filter_map(|vendor| {
                                let endpoint = reviewed_catalog_endpoint(vendor)?;
                                Some((vendor.key.clone(), endpoint.to_string()))
                            })
                            .collect();
                    }
                    out.yolo_grant_projects = config.yolo_grant_projects;
                }
                match registry {
                    Ok(r) => out.registry = Some(r),
                    Err(_) => out.issues.push(
                        "Could not read provider settings. Correct the provider file and reload."
                            .into(),
                    ),
                }
            }
            FAVORITES => {
                out.revisions.favorites = doc.revision;
                match serde_json::from_str::<Vec<String>>(&doc.text) {
                    Ok(f) => out.favorites = f,
                    Err(_) => out
                        .issues
                        .push("Could not read favorites. Save a new list to replace them.".into()),
                }
            }
            legacy::ID => {
                out.revisions.legacy = doc.revision;
                let raw = parse(&doc.text)?;
                let table = raw["provider"]
                    .as_table()
                    .ok_or("Invalid legacy provider")?;
                let id = legacy_id.as_deref().ok_or("Legacy provider unavailable")?;
                out.legacy = Some(Legacy {
                    id: id.into(),
                    model: raw.get("model").and_then(|m| cell(Key::Model, m)),
                    fields: values(table, LEGACY_KEYS),
                });
            }
            _ => {}
        }
    }
    out.revisions.keys = key_revision(home)?;
    for (name, template) in s.presets {
        if let Some(row) = registry(&template)?.providers.into_iter().next() {
            out.presets.push((name, row))
        }
    }
    Ok(out)
}
fn patch(table: &mut Table, changes: Changes, allowed: &[Key]) -> Result<(), RelayError> {
    for (k, v) in changes {
        if !allowed.contains(&k) {
            return Err("This field is not available for this setting.".into());
        }
        let item = match v {
            None => {
                table.remove(k.name());
                continue;
            }
            Some(Cell::Private) => {
                return Err("Private fields may be left unchanged or replaced.".into());
            }
            Some(Cell::Text(s)) => value(s),
            Some(Cell::Bool(b)) => value(b),
            Some(Cell::Integer(i)) => value(i),
            Some(Cell::List(list)) => value(list.into_iter().collect::<Array>()),
        };
        table.insert(k.name(), item);
    }
    Ok(())
}
fn edit_models(p: &mut Table, changes: Vec<RowEdit>) -> Result<(), RelayError> {
    if changes.is_empty() {
        return Ok(());
    }
    let mut models = p
        .remove("models")
        .map(|i| i.into_array_of_tables().map_err(|_| "Invalid model table"))
        .transpose()?
        .unwrap_or_default();
    for change in changes {
        let index = change
            .original
            .as_deref()
            .map(|id| {
                models
                    .iter()
                    .position(|t| t.get("id").and_then(Item::as_str) == Some(id))
                    .ok_or("Model changed on disk. Review the current model list.")
            })
            .transpose()?;
        if let Some(id) = change.id {
            let duplicate = models
                .iter()
                .enumerate()
                .any(|(i, t)| Some(i) != index && t.get("id").and_then(Item::as_str) == Some(&id));
            if duplicate {
                return Err("A model with that ID already exists.".into());
            }
            let t = if let Some(i) = index {
                models.get_mut(i).unwrap()
            } else {
                models.push(Table::new());
                let i = models.len() - 1;
                models.get_mut(i).unwrap()
            };
            patch(t, change.fields, MODEL_KEYS)?;
            if t.get("id").and_then(Item::as_str) != Some(&id) {
                t["id"] = value(id)
            }
        } else if let Some(i) = index {
            models.remove(i);
        } else {
            return Err("Missing model ID".into());
        }
    }
    if !models.is_empty() {
        p["models"] = Item::ArrayOfTables(models);
    }
    Ok(())
}
fn edit_providers(doc: &mut DocumentMut, changes: Vec<ProviderEdit>) -> Result<(), RelayError> {
    let mut table = doc
        .remove("providers")
        .map(|i| i.into_table().map_err(|_| "Invalid providers table"))
        .transpose()?
        .unwrap_or_else(|| {
            let mut t = Table::new();
            t.set_implicit(true);
            t
        });
    for change in changes {
        let row = change.row;
        let existing = row
            .original
            .as_ref()
            .map(|old| {
                table
                    .remove(old)
                    .ok_or("Provider changed on disk. Review the current provider list.")
            })
            .transpose()?;
        if let Some(id) = row.id {
            if table.contains_key(&id) {
                return Err("A provider with that ID already exists.".into());
            }
            let mut p = existing
                .map(|i| i.into_table().map_err(|_| "Invalid provider"))
                .transpose()?
                .unwrap_or_default();
            patch(&mut p, row.fields, PROVIDER_KEYS)?;
            edit_models(&mut p, change.models)?;
            table.insert(&id, Item::Table(p));
        } else if row.original.is_none() {
            return Err("Missing provider ID".into());
        }
    }
    doc["providers"] = Item::Table(table);
    Ok(())
}
pub(super) fn apply(home: &Path, revision: &str, edit: Edit) -> Result<Outcome, RelayError> {
    let id = match &edit {
        Edit::Providers { .. } | Edit::Search { .. } => REGISTRY,
        Edit::Favorites { .. } => FAVORITES,
        Edit::Legacy { .. } => legacy::ID,
    };
    let (current, legacy_id) = if id == legacy::ID {
        let (doc, id, _) =
            legacy::projection(home)?.ok_or("The legacy provider is no longer selected.")?;
        (doc, Some(id))
    } else {
        (document(home, id)?, None)
    };
    if current.revision != revision {
        return Ok(Outcome::ChangedOnDisk {
            revision: current.revision,
        });
    }
    match edit {
        Edit::Favorites { models } => {
            save_document(home, id, &serde_json::to_string_pretty(&models)?)?
        }
        Edit::Legacy { id, mut fields } => {
            if legacy_id.as_ref() != Some(&id) {
                return Err("The selected legacy provider changed.".into());
            }
            let mut raw = parse(&current.text)?;
            if let Some(model) = fields.remove(&Key::Model) {
                patch(
                    raw.as_table_mut(),
                    [(Key::Model, model)].into(),
                    &[Key::Model],
                )?;
            }
            patch(
                raw["provider"]
                    .as_table_mut()
                    .ok_or("Invalid legacy provider")?,
                fields,
                LEGACY_KEYS,
            )?;
            legacy::save(home, revision, &raw.to_string())?;
        }
        edit => {
            let mut raw = parse(&current.text)?;
            match edit {
                Edit::Providers { changes } => edit_providers(&mut raw, changes)?,
                Edit::Search { fields } => {
                    if !fields.is_empty() {
                        if raw.get("search").is_none() {
                            raw["search"] = Item::Table(Table::new());
                            raw["search"]["enabled"] = value(false);
                        }
                        patch(
                            raw["search"]
                                .as_table_mut()
                                .ok_or("Invalid search configuration")?,
                            fields,
                            SEARCH_KEYS,
                        )?
                    }
                }
                _ => unreachable!(),
            }
            let empty = raw
                .get("providers")
                .and_then(Item::as_table)
                .is_none_or(Table::is_empty);
            if empty
                && raw
                    .get("search")
                    .is_some_and(|s| s.get("enabled").and_then(Item::as_bool) != Some(false))
            {
                return Err("Add a provider before enabling web search.".into());
            }
            if empty
                && raw
                    .iter()
                    .any(|(k, _)| !matches!(k, "providers" | "search" | "host"))
            {
                return Err("Removing the last provider would also remove other configuration. Keep a provider or move those settings first.".into());
            }
            if empty {
                raw.remove("providers");
                raw.remove("search");
            }
            save_document(
                home,
                REGISTRY,
                &if raw.is_empty() {
                    String::new()
                } else {
                    raw.to_string()
                },
            )?;
        }
    }
    Ok(Outcome::Applied)
}
pub(super) async fn test_provider(
    home: &Path,
    id: &str,
    revision: &str,
) -> Result<usize, RelayError> {
    Ok(saved_provider_catalog(home, id, revision, None)
        .await?
        .len())
}

pub(super) async fn discover_provider_models(
    home: &Path,
    id: &str,
    revision: &str,
    expected_catalog_endpoint: &str,
) -> Result<Vec<String>, RelayError> {
    const MAX_DISCOVERED_MODEL_IDS: usize = 1024;
    Ok(
        saved_provider_catalog(home, id, revision, Some(expected_catalog_endpoint))
            .await?
            .into_iter()
            .map(|model| model.id)
            .take(MAX_DISCOVERED_MODEL_IDS)
            .collect(),
    )
}

pub(super) async fn probe_provider(
    home: &Path,
    id: &str,
    revision: &str,
    expected_base_url: &str,
) -> Result<ProbeResult, RelayError> {
    const MAX_DISCOVERED_MODEL_IDS: usize = 1024;
    const MAX_FALLBACK_PROBES: usize = 5;

    let (vendor, key, has_explicit_models_url) = {
        let _lock = setup::lock_config(home)?;
        let current = document(home, REGISTRY)?;
        if revision.is_empty() || current.revision != revision {
            return Err("Provider settings changed on disk. Reload before testing.".into());
        }
        let doc = parse(&current.text)?;
        let has_explicit_models_url = doc
            .get("providers")
            .and_then(Item::as_table)
            .and_then(|providers| providers.get(id))
            .and_then(Item::as_table)
            .is_some_and(|table| table.get("models_url").is_some());
        let mut config = CodeoxConfig::load_from_str(&current.text)?;
        let index = config
            .vendors
            .iter()
            .position(|vendor| vendor.key == id)
            .ok_or("Save this provider before testing.")?;
        let vendor = &config.vendors[index];
        let expected_url = (!private(Key::BaseUrl, expected_base_url))
            .then(|| reqwest::Url::parse(expected_base_url).ok())
            .flatten();
        if looks_like_credential(&vendor.key)
            || private(Key::BaseUrl, vendor.base_url.as_str())
            || private(Key::ModelsUrl, vendor.models_url.as_str())
            || expected_url.as_ref() != Some(&vendor.base_url)
        {
            return Err("Provider settings changed. Reload before testing.".into());
        }
        let keys = SavedKeys::for_config(home, &config)?;
        let key = vendor
            .api_key(&|name| keys.get(name))
            .ok_or("This provider needs a configured API key.")?;
        (
            config.vendors.swap_remove(index),
            key,
            has_explicit_models_url,
        )
    };

    let client = upstream_client()?;
    let deadline = tokio::time::Instant::now() + crate::CATALOG_TIMEOUT;
    let sanitize = |mut catalog: crate::catalog::ProviderModels,
                    wire: crate::provider::Wire,
                    openrouter: bool| {
        if openrouter {
            catalog.retain_wire(wire);
        }
        catalog.retain_ids(|model_id| {
            alias_for(id, model_id, None).is_ok()
                && !looks_like_credential(model_id)
                && !model_id.contains(key.expose())
        });
        crate::catalog::merge_models(Some(catalog), &[])
            .into_iter()
            .map(|model| model.id)
            .take(MAX_DISCOVERED_MODEL_IDS)
            .collect::<Vec<_>>()
    };

    let first_result = crate::discover(&client, &vendor, &key, deadline, None).await;
    let first_err = match first_result {
        Ok(catalog) => {
            let models = sanitize(catalog, vendor.wire, vendor.is_openrouter());
            return Ok(ProbeResult {
                matched_saved: true,
                base_url: vendor.base_url.to_string(),
                wire_api: vendor.wire.as_str().to_owned(),
                models,
            });
        }
        Err(err) => err,
    };

    if has_explicit_models_url
        || matches!(
            first_err.as_str(),
            "startup deadline reached" | "catalog deadline reached" | "request failed"
        )
    {
        return Err(first_err.into());
    }

    let original_origin = vendor.base_url.origin();
    let probe_signature = |candidate: &Vendor| -> (String, bool) {
        let uses_x_api_key = candidate
            .discovery_headers(&key)
            .is_ok_and(|headers| headers.contains_key("x-api-key"));
        (
            crate::discovery_url(candidate, None).to_string(),
            uses_x_api_key,
        )
    };
    let mut tried = std::collections::BTreeSet::new();
    tried.insert(probe_signature(&vendor));

    let candidates = same_origin_probe_candidates(&vendor);
    for candidate in candidates.into_iter().take(MAX_FALLBACK_PROBES) {
        if candidate.base_url.origin() != original_origin
            || candidate.models_url.origin() != original_origin
        {
            continue;
        }
        if !tried.insert(probe_signature(&candidate)) {
            continue;
        }
        if let Ok(catalog) = crate::discover(&client, &candidate, &key, deadline, None).await {
            let models = sanitize(catalog, candidate.wire, candidate.is_openrouter());
            return Ok(ProbeResult {
                matched_saved: false,
                base_url: candidate.base_url.to_string(),
                wire_api: candidate.wire.as_str().to_owned(),
                models,
            });
        }
    }

    Err(first_err.into())
}

fn candidate_vendor(
    template: &Vendor,
    base_url: reqwest::Url,
    wire: crate::provider::Wire,
) -> Option<Vendor> {
    if base_url.origin() != template.base_url.origin() {
        return None;
    }
    let models_url = if base_url.scheme() == "https"
        && base_url.host_str() == Some("opencode.ai")
        && base_url.port_or_known_default() == Some(443)
        && matches!(
            base_url.path().trim_end_matches('/'),
            "/inference/go/openai/v1" | "/inference/go/anthropic/v1"
        ) {
        reqwest::Url::parse("https://opencode.ai/inference/go/v1/models").ok()?
    } else if wire == crate::provider::Wire::AnthropicMessages
        && let Some(catalog) = crate::provider::alibaba_messages_catalog(&base_url)
    {
        catalog
    } else if crate::provider::is_openrouter_url(&base_url) {
        crate::provider::openrouter_models_url(&base_url)
    } else {
        crate::provider::default_models_url(&base_url)
    };
    if models_url.origin() != template.base_url.origin() {
        return None;
    }
    let mut next = template.clone();
    next.base_url = base_url;
    next.models_url = models_url;
    next.wire = wire;
    Some(next)
}

fn same_origin_probe_candidates(vendor: &Vendor) -> Vec<Vendor> {
    use crate::provider::Wire;
    use crate::settings_protocol::endpoint::{alibaba_chat_base_path, toggle_v1_url};

    let mut out = Vec::new();
    let toggled =
        toggle_v1_url(vendor.base_url.as_str()).and_then(|raw| reqwest::Url::parse(&raw).ok());

    // 1. Same wire with toggled `/v1` (adds `/v1` when missing, or removes `/v1` when extra).
    if let Some(url) = &toggled
        && let Some(candidate) = candidate_vendor(vendor, url.clone(), vendor.wire)
    {
        out.push(candidate);
    }

    // 2. Known same-origin hosted paths (OpenRouter, Alibaba, OpenCode Go).
    if vendor.base_url.scheme() == "https"
        && vendor.base_url.port_or_known_default() == Some(443)
        && let Some(host) = vendor.base_url.host_str()
    {
        if host == "openrouter.ai" || host.ends_with(".openrouter.ai") {
            let mut url = vendor.base_url.clone();
            url.set_path("/api/v1");
            if let Some(candidate) = candidate_vendor(vendor, url, vendor.wire) {
                out.push(candidate);
            }
        } else if host.ends_with(".aliyuncs.com") {
            if let Some(chat_path) = alibaba_chat_base_path(host) {
                let mut url = vendor.base_url.clone();
                url.set_path(chat_path);
                if let Some(candidate) = candidate_vendor(vendor, url, Wire::ChatCompletions) {
                    out.push(candidate);
                }
            }
            let mut anth = vendor.base_url.clone();
            anth.set_path("/apps/anthropic/v1");
            if let Some(candidate) = candidate_vendor(vendor, anth, Wire::AnthropicMessages) {
                out.push(candidate);
            }
        } else if host == "opencode.ai" {
            let mut openai = vendor.base_url.clone();
            openai.set_path("/inference/go/openai/v1");
            if let Some(candidate) = candidate_vendor(vendor, openai, Wire::ChatCompletions) {
                out.push(candidate);
            }
            let mut anth = vendor.base_url.clone();
            anth.set_path("/inference/go/anthropic/v1");
            if let Some(candidate) = candidate_vendor(vendor, anth, Wire::AnthropicMessages) {
                out.push(candidate);
            }
        }
    }

    // 3. Alternate wire auth (Bearer vs Anthropic x-api-key) on saved URL and toggled `/v1`.
    let alt_wire = match vendor.wire {
        Wire::AnthropicMessages => Wire::ChatCompletions,
        Wire::Responses | Wire::ChatCompletions => Wire::AnthropicMessages,
    };
    if let Some(candidate) = candidate_vendor(vendor, vendor.base_url.clone(), alt_wire) {
        out.push(candidate);
    }
    if let Some(url) = toggled
        && let Some(candidate) = candidate_vendor(vendor, url, alt_wire)
    {
        out.push(candidate);
    }

    out
}

async fn saved_provider_catalog(
    home: &Path,
    id: &str,
    revision: &str,
    expected_catalog_endpoint: Option<&str>,
) -> Result<Vec<crate::catalog::ModelSpec>, RelayError> {
    let (vendor, key) = {
        // Capture the reviewed configuration and its scoped key together,
        // then release the settings lock before the provider request.
        let _lock = expected_catalog_endpoint
            .map(|_| setup::lock_config(home))
            .transpose()?;
        let current = document(home, REGISTRY)?;
        if current.revision != revision {
            return Err("Provider settings changed on disk. Reload before testing.".into());
        }
        let mut config = CodeoxConfig::load_from_str(&current.text)?;
        let index = config
            .vendors
            .iter()
            .position(|vendor| vendor.key == id)
            .ok_or("Save this provider before testing.")?;
        let vendor = &config.vendors[index];
        if let Some(expected) = expected_catalog_endpoint
            && (revision.is_empty()
                || reviewed_catalog_endpoint(vendor).is_none_or(|url| url.as_str() != expected))
        {
            return Err(
                "Provider catalog settings changed. Reload before discovering models.".into(),
            );
        }
        let keys = SavedKeys::for_config(home, &config)?;
        let key = vendor
            .api_key(&|name| keys.get(name))
            .ok_or("This provider needs a configured API key.")?;
        (config.vendors.swap_remove(index), key)
    };
    let deadline = tokio::time::Instant::now() + crate::CATALOG_TIMEOUT;
    let mut catalog = crate::discover(
        &upstream_client()?,
        &vendor,
        &key,
        deadline,
        // The provider page lists models for both Codex and Claude sessions.
        None,
    )
    .await?;
    if expected_catalog_endpoint.is_some() {
        if vendor.is_openrouter() {
            catalog.retain_wire(vendor.wire);
        }
        catalog.retain_ids(|model_id| {
            alias_for(id, model_id, None).is_ok()
                && !looks_like_credential(model_id)
                && !model_id.contains(key.expose())
        });
    }
    Ok(crate::catalog::merge_models(Some(catalog), &[]))
}
