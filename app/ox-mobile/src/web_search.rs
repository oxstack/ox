//! Brave Search settings for a paired OX Mobile host, kept apart from the GPUI
//! screen so snapshot projection, validation, and `Edit::Search` construction
//! are unit-tested on the host.

use crate::provider_setup::{reserved_env_name, valid_env_name};
use ox_desk_core::settings_protocol::{
    self as protocol,
    model::{Cell, Changes, Edit, Key, Snapshot, Values},
};

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) mod screen;

pub(crate) const BRAVE_SCOPE: &str = "https://api.search.brave.com/";
pub(crate) const DEFAULT_CREDENTIAL_ENV: &str = "BRAVE_SEARCH_API_KEY";
pub(crate) const MAX_RESULTS_MIN: i64 = 1;
pub(crate) const MAX_RESULTS_MAX: i64 = 20;
pub(crate) const TIMEOUT_MIN: i64 = 1;
pub(crate) const TIMEOUT_MAX: i64 = 120;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FieldState<T> {
    Editable(T),
    Private,
}

impl<T> FieldState<T> {
    pub(crate) fn editable(&self) -> Option<&T> {
        match self {
            Self::Editable(value) => Some(value),
            Self::Private => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BraveKey {
    pub name: String,
    pub scope: String,
    pub configured: bool,
    pub saved: bool,
    pub environment: bool,
    pub replaces_scope: Option<String>,
}

impl BraveKey {
    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn status(&self) -> &'static str {
        match (self.configured, self.environment, self.saved) {
            (false, _, true) => "Saved · enable Brave Search on this host to use the key",
            (false, _, false) => "Enable Brave Search to configure this key",
            (_, true, true) => "Environment key overrides saved key",
            (_, true, false) => "Using environment key",
            (_, false, true) => "Saved key configured",
            _ => "No key configured",
        }
    }

    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn action(&self) -> &'static str {
        if self.saved || self.replaces_scope.is_some() {
            "Replace key"
        } else {
            "Save key"
        }
    }
}

/// The host's `[search]` table projected to values safe to display and edit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SearchView {
    pub registry_readable: bool,
    pub registry_revision: String,
    pub keys_revision: String,
    pub enabled: FieldState<bool>,
    pub credential_env: FieldState<Option<String>>,
    pub max_results: FieldState<Option<i64>>,
    pub timeout_seconds: FieldState<Option<i64>>,
    pub key: Option<BraveKey>,
}

impl SearchView {
    pub(crate) fn effective_env_name(&self) -> &str {
        self.credential_env
            .editable()
            .and_then(|value| value.as_deref())
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(DEFAULT_CREDENTIAL_ENV)
    }

    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn is_enabled(&self) -> bool {
        matches!(self.enabled, FieldState::Editable(true))
    }
}

pub(crate) struct SearchDraft<'a> {
    pub enabled: bool,
    pub credential_env: &'a str,
    pub max_results: &'a str,
    pub timeout_seconds: &'a str,
}

pub(crate) fn from_snapshot(snapshot: &Snapshot) -> SearchView {
    let Some(registry) = snapshot.registry.as_ref() else {
        return SearchView {
            registry_readable: false,
            registry_revision: snapshot.revisions.registry.clone(),
            keys_revision: snapshot.revisions.keys.clone(),
            enabled: FieldState::Editable(false),
            credential_env: FieldState::Editable(None),
            max_results: FieldState::Editable(None),
            timeout_seconds: FieldState::Editable(None),
            key: None,
        };
    };
    let search = &registry.search;
    let enabled = match search.get(&Key::Enabled) {
        None => FieldState::Editable(false),
        Some(Cell::Bool(value)) => FieldState::Editable(*value),
        Some(_) => FieldState::Private,
    };
    let credential_env = match search.get(&Key::CredentialEnv) {
        None => FieldState::Editable(None),
        Some(Cell::Text(value)) => {
            let trimmed = value.trim();
            FieldState::Editable((!trimmed.is_empty()).then(|| trimmed.to_owned()))
        }
        Some(_) => FieldState::Private,
    };
    let max_results = match search.get(&Key::MaxResults) {
        None => FieldState::Editable(None),
        Some(Cell::Integer(value)) => FieldState::Editable(Some(*value)),
        Some(_) => FieldState::Private,
    };
    let timeout_seconds = match search.get(&Key::TimeoutSeconds) {
        None => FieldState::Editable(None),
        Some(Cell::Integer(value)) => FieldState::Editable(Some(*value)),
        Some(_) => FieldState::Private,
    };
    let effective_env = credential_env
        .editable()
        .and_then(|value| value.as_deref())
        .unwrap_or(DEFAULT_CREDENTIAL_ENV);
    let key = snapshot
        .credentials
        .iter()
        .find(|cred| cred.scope == BRAVE_SCOPE && cred.name == effective_env)
        .or_else(|| {
            snapshot
                .credentials
                .iter()
                .find(|cred| cred.scope == BRAVE_SCOPE)
        })
        .map(|cred| BraveKey {
            name: cred.name.clone(),
            scope: cred.scope.clone(),
            configured: cred.configured,
            saved: cred.saved,
            environment: cred.environment,
            replaces_scope: snapshot
                .credentials
                .iter()
                .find(|saved| saved.saved && saved.name == cred.name && saved.scope != cred.scope)
                .map(|saved| {
                    saved
                        .scope
                        .split_once('?')
                        .map_or(saved.scope.as_str(), |(url, _)| url)
                        .to_owned()
                }),
        });
    SearchView {
        registry_readable: true,
        registry_revision: snapshot.revisions.registry.clone(),
        keys_revision: snapshot.revisions.keys.clone(),
        enabled,
        credential_env,
        max_results,
        timeout_seconds,
        key,
    }
}

/// Extract the host's Brave Search enabled flag from a raw `read_rows` reply
/// without adding an extra network round-trip on Settings load.
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) fn enabled_from_rows(rows: &serde_json::Value) -> Option<bool> {
    let registry = rows.get("registry")?.as_object()?;
    let search = registry
        .get("search")
        .and_then(serde_json::Value::as_object);
    let Some(cell) = search.and_then(|map| map.get("enabled")) else {
        return Some(false);
    };
    if cell.get("type").and_then(serde_json::Value::as_str) == Some("bool") {
        cell.get("value").and_then(serde_json::Value::as_bool)
    } else {
        None
    }
}

/// Build the revision-checked `Edit::Search` request containing only the
/// changed editable fields. Private cells stay untouched on the host.
pub(crate) fn edit_request(
    view: &SearchView,
    draft: SearchDraft<'_>,
) -> Result<protocol::Request, String> {
    if !view.registry_readable || view.registry_revision.is_empty() {
        return Err("Web search settings could not be read from this host.".into());
    }
    let mut fields = Changes::new();

    if let FieldState::Editable(before) = view.enabled
        && draft.enabled != before
    {
        fields.insert(Key::Enabled, Some(Cell::Bool(draft.enabled)));
    }

    if let FieldState::Editable(before) = &view.credential_env {
        let trimmed = draft.credential_env.trim();
        if !trimmed.is_empty() {
            if !valid_env_name(trimmed) {
                return Err(
                    "Enter a key environment variable name such as BRAVE_SEARCH_API_KEY, not the key value."
                        .into(),
                );
            }
            if reserved_env_name(trimmed) {
                return Err(
                    "That environment variable is reserved by OX. Choose another name.".into(),
                );
            }
        }
        let next = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        if &next != before {
            fields.insert(Key::CredentialEnv, next.map(Cell::Text));
        }
    }

    if let FieldState::Editable(before) = &view.max_results {
        let next = parse_bounded_int(
            draft.max_results,
            MAX_RESULTS_MIN,
            MAX_RESULTS_MAX,
            "Maximum results must be a whole number from 1 to 20.",
        )?;
        if &next != before {
            fields.insert(Key::MaxResults, next.map(Cell::Integer));
        }
    }

    if let FieldState::Editable(before) = &view.timeout_seconds {
        let next = parse_bounded_int(
            draft.timeout_seconds,
            TIMEOUT_MIN,
            TIMEOUT_MAX,
            "Timeout must be a whole number from 1 to 120 seconds.",
        )?;
        if &next != before {
            fields.insert(Key::TimeoutSeconds, next.map(Cell::Integer));
        }
    }

    if fields.is_empty() {
        return Err("Change a web search setting before saving.".into());
    }

    Ok(protocol::Request::Edit {
        revision: view.registry_revision.clone(),
        edit: Edit::Search { fields },
    })
}

fn parse_bounded_int(
    raw: &str,
    min: i64,
    max: i64,
    error: &'static str,
) -> Result<Option<i64>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<i64>()
        .ok()
        .filter(|value| (*value >= min) && (*value <= max))
        .map(Some)
        .ok_or_else(|| error.into())
}

/// Resolve the Brave Search env variable name from a `Values` map, used by
/// `provider_keys` so saved Brave keys remain labeled even when search is off.
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) fn search_credential_env(fields: &Values) -> &str {
    match fields.get(&Key::CredentialEnv) {
        Some(Cell::Text(name)) if !name.trim().is_empty() => name.trim(),
        _ => DEFAULT_CREDENTIAL_ENV,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn snapshot(search: Value, credentials: Value) -> Snapshot {
        serde_json::from_value(json!({
            "version": 1,
            "revisions": {
                "registry": "reg-1",
                "favorites": "",
                "legacy": "",
                "keys": "keys-1"
            },
            "registry": {"providers": [], "search": search},
            "legacy": null,
            "favorites": [],
            "credentials": credentials,
            "models": [],
            "api_provider": null,
            "chatgpt_account": null,
            "claude_account": false,
            "presets": [],
            "issues": [],
            "yolo_grant_projects": []
        }))
        .expect("synthetic snapshot")
    }

    #[test]
    fn snapshot_projection_reads_search_fields_and_brave_key_status() {
        let snap = snapshot(
            json!({
                "enabled": {"type": "bool", "value": true},
                "env_key": {"type": "text", "value": "MY_BRAVE_KEY"},
                "max_results": {"type": "integer", "value": 12},
                "timeout_seconds": {"type": "integer", "value": 45}
            }),
            json!([{
                "name": "MY_BRAVE_KEY",
                "scope": "https://api.search.brave.com/",
                "configured": true,
                "saved": true,
                "environment": false
            }]),
        );
        let view = from_snapshot(&snap);
        assert!(view.registry_readable);
        assert_eq!(view.enabled, FieldState::Editable(true));
        assert_eq!(
            view.credential_env,
            FieldState::Editable(Some("MY_BRAVE_KEY".into()))
        );
        assert_eq!(view.max_results, FieldState::Editable(Some(12)));
        assert_eq!(view.timeout_seconds, FieldState::Editable(Some(45)));
        assert_eq!(view.effective_env_name(), "MY_BRAVE_KEY");
        let key = view.key.as_ref().expect("brave key");
        assert!(key.configured && key.saved && !key.environment);
        assert_eq!(key.action(), "Replace key");
    }

    #[test]
    fn edit_request_patches_only_changed_fields_and_clears_blank_values() {
        let snap = snapshot(
            json!({
                "enabled": {"type": "bool", "value": false},
                "max_results": {"type": "integer", "value": 8}
            }),
            json!([]),
        );
        let view = from_snapshot(&snap);
        let request = edit_request(
            &view,
            SearchDraft {
                enabled: true,
                credential_env: " CUSTOM_BRAVE_KEY ",
                max_results: "",
                timeout_seconds: "60",
            },
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            json!({
                "action": "edit",
                "revision": "reg-1",
                "edit": {
                    "section": "search",
                    "fields": {
                        "enabled": {"type": "bool", "value": true},
                        "env_key": {"type": "text", "value": "CUSTOM_BRAVE_KEY"},
                        "max_results": Value::Null,
                        "timeout_seconds": {"type": "integer", "value": 60}
                    }
                }
            })
        );
    }

    #[test]
    fn validation_rejects_out_of_range_numbers_and_invalid_env_names() {
        let view = from_snapshot(&snapshot(json!({}), json!([])));

        for bad_results in ["0", "-1", "21", "abc", "4.5"] {
            let err = edit_request(
                &view,
                SearchDraft {
                    enabled: true,
                    credential_env: "",
                    max_results: bad_results,
                    timeout_seconds: "",
                },
            )
            .err()
            .expect("must reject invalid max_results");
            assert!(err.contains("1 to 20"), "{bad_results}: {err}");
        }

        for bad_timeout in ["0", "-5", "121", "10s"] {
            let err = edit_request(
                &view,
                SearchDraft {
                    enabled: true,
                    credential_env: "",
                    max_results: "",
                    timeout_seconds: bad_timeout,
                },
            )
            .err()
            .expect("must reject invalid timeout");
            assert!(err.contains("1 to 120"), "{bad_timeout}: {err}");
        }

        for bad_env in [
            "BSA-secret-value",
            "123_KEY",
            "OX_GATEWAY_KEY",
            "CODEOX_TOKEN",
        ] {
            assert!(
                edit_request(
                    &view,
                    SearchDraft {
                        enabled: true,
                        credential_env: bad_env,
                        max_results: "",
                        timeout_seconds: "",
                    },
                )
                .is_err(),
                "must reject {bad_env}"
            );
        }

        // Unchanged draft returns an error rather than sending an empty patch.
        assert!(
            edit_request(
                &view,
                SearchDraft {
                    enabled: false,
                    credential_env: "",
                    max_results: "",
                    timeout_seconds: "",
                },
            )
            .is_err()
        );
    }

    #[test]
    fn private_search_cells_stay_untouched_when_other_fields_change() {
        let snap = snapshot(
            json!({
                "enabled": {"type": "bool", "value": false},
                "env_key": {"type": "private"},
                "max_results": {"type": "private"},
                "timeout_seconds": {"type": "integer", "value": 30}
            }),
            json!([]),
        );
        let view = from_snapshot(&snap);
        assert_eq!(view.credential_env, FieldState::Private);
        assert_eq!(view.max_results, FieldState::Private);
        let request = edit_request(
            &view,
            SearchDraft {
                enabled: true,
                credential_env: "IGNORED_KEY",
                max_results: "999",
                timeout_seconds: "30",
            },
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(request).unwrap()["edit"]["fields"],
            json!({"enabled": {"type": "bool", "value": true}})
        );
    }

    #[test]
    fn enabled_from_rows_reads_bool_default_and_unreadable_states() {
        assert_eq!(
            enabled_from_rows(&json!({
                "registry": {"search": {"enabled": {"type": "bool", "value": true}}}
            })),
            Some(true)
        );
        assert_eq!(
            enabled_from_rows(&json!({
                "registry": {"search": {"enabled": {"type": "bool", "value": false}}}
            })),
            Some(false)
        );
        assert_eq!(
            enabled_from_rows(&json!({"registry": {"search": {}}})),
            Some(false)
        );
        assert_eq!(enabled_from_rows(&json!({"registry": null})), None);
        assert_eq!(
            enabled_from_rows(&json!({
                "registry": {"search": {"enabled": {"type": "private"}}}
            })),
            None
        );
    }
}
