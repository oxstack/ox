//! Build the one allowed provider change from its rendered registry row.
//!
//! The phone edits only fields the host already projected as visible text.
//! A missing value may be redacted, malformed or absent, so it stays on the
//! host. The typed `Edit` request carries only the changed visible fields and
//! leaves the provider ID, protocol, options, models and credentials alone.

use super::{ProviderView, adapter};
use ox_desk_core::settings_protocol::{
    Request,
    model::{Cell, Changes, Edit, Key, ProviderEdit, RowEdit},
};
use url::Url;

pub(crate) fn visible_name(provider: &ProviderView) -> Option<&str> {
    // A missing projection may be redacted or malformed. Only a host's
    // visible text proves a value we can safely edit in this form.
    provider
        .name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
}

/// A visible endpoint is safe to show and edit only when the host's public
/// projection rule still holds: a parseable URL with no embedded credential,
/// query or fragment. Anything else is treated as private and stays hidden.
pub(crate) fn visible_base_url(provider: &ProviderView) -> Option<&str> {
    let base_url = provider.base_url.as_deref()?.trim();
    valid_base_url(base_url).then_some(base_url)
}

/// The host revalidates the URL and its relationship to other provider fields.
pub(crate) fn valid_base_url(base_url: &str) -> bool {
    let Ok(url) = Url::parse(base_url.trim()) else {
        return false;
    };
    let loopback = match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => return false,
    };
    (url.scheme() == "https" || (url.scheme() == "http" && loopback))
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

pub(crate) fn editable(provider: &ProviderView) -> bool {
    visible_name(provider).is_some()
        || visible_base_url(provider).is_some()
        || provider
            .adapter
            .iter()
            .any(|field| matches!(field.setting, adapter::Setting::Editable(_)))
}

/// The trimmed display name, when the host shows one and the phone changed it.
pub(crate) fn name_change(provider: &ProviderView, input: Option<&str>) -> Option<String> {
    let old = visible_name(provider)?;
    let name = input?.trim();
    (!name.is_empty() && name != old.trim()).then(|| name.to_owned())
}

/// The trimmed endpoint, when the host shows one and the phone changed it.
pub(crate) fn base_url_change(provider: &ProviderView, input: Option<&str>) -> Option<String> {
    let old = visible_base_url(provider)?;
    let base_url = input?.trim();
    (!base_url.is_empty() && base_url != old).then(|| base_url.to_owned())
}

pub(crate) struct Target {
    pub id: String,
    pub revision: String,
}

impl Target {
    pub(crate) fn current<'a>(
        &self,
        providers: &'a [ProviderView],
        revision: &str,
    ) -> Option<&'a ProviderView> {
        if self.revision.is_empty() || self.revision != revision {
            return None;
        }
        providers
            .iter()
            .find(|provider| provider.id == self.id && editable(provider))
    }

    #[cfg(test)]
    fn request(
        &self,
        providers: &[ProviderView],
        revision: &str,
        name: Option<&str>,
        base_url: Option<&str>,
    ) -> Option<Request> {
        self.request_with_adapter(providers, revision, name, base_url, &adapter::Draft::new())
    }

    pub(crate) fn request_with_adapter(
        &self,
        providers: &[ProviderView],
        revision: &str,
        name: Option<&str>,
        base_url: Option<&str>,
        draft: &adapter::Draft,
    ) -> Option<Request> {
        let provider = self.current(providers, revision)?;
        // A visible field must stay non-empty: this form replaces values and
        // never clears a provider's name or endpoint.
        if visible_name(provider).is_some() && name.is_some_and(|value| value.trim().is_empty()) {
            return None;
        }
        if visible_base_url(provider).is_some()
            && base_url.is_some_and(|value| !valid_base_url(value))
        {
            return None;
        }
        let mut fields = Changes::new();
        if let Some(name) = name_change(provider, name) {
            fields.insert(Key::Name, Some(Cell::Text(name)));
        }
        if let Some(base_url) = base_url_change(provider, base_url) {
            fields.insert(Key::BaseUrl, Some(Cell::Text(base_url)));
        }
        fields.extend(adapter::changes(&provider.adapter, draft).ok()?);
        if fields.is_empty() {
            return None;
        }
        Some(Request::Edit {
            revision: self.revision.clone(),
            edit: Edit::Providers {
                changes: vec![ProviderEdit {
                    row: RowEdit {
                        original: Some(self.id.clone()),
                        id: Some(self.id.clone()),
                        fields,
                    },
                    models: Vec::new(),
                }],
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::settings_protocol::model::{ProviderRow, Registry, Snapshot};
    use serde_json::json;

    fn providers_and_target() -> (Vec<ProviderView>, Target) {
        let rows = [
            (
                "visible",
                Some(Cell::Text("Old".into())),
                Some(Cell::Text("https://models.example.test/v1".into())),
            ),
            (
                "name-only",
                Some(Cell::Text("Old".into())),
                Some(Cell::Private),
            ),
            (
                "url-only",
                Some(Cell::Private),
                Some(Cell::Text("https://url-only.example.test/v1".into())),
            ),
            ("private", Some(Cell::Private), Some(Cell::Private)),
            ("non-text", Some(Cell::Integer(123)), Some(Cell::Integer(7))),
            ("missing", None, None),
            (
                "malformed-url",
                Some(Cell::Text("Old".into())),
                Some(Cell::Text("not a URL".into())),
            ),
            (
                "credential-url",
                Some(Cell::Text("Old".into())),
                Some(Cell::Text(
                    "https://fixture:private@models.example.test/v1".into(),
                )),
            ),
            (
                "query-url",
                Some(Cell::Text("Old".into())),
                Some(Cell::Text(
                    "https://models.example.test/v1?key=private".into(),
                )),
            ),
            (
                "fragment-url",
                Some(Cell::Text("Old".into())),
                Some(Cell::Text("https://models.example.test/v1#private".into())),
            ),
        ]
        .map(|(id, name, base_url)| ProviderRow {
            id: id.into(),
            fields: [(Key::Name, name), (Key::BaseUrl, base_url)]
                .into_iter()
                .filter_map(|(key, cell)| Some((key, cell?)))
                .collect(),
            models: Vec::new(),
        });
        let snapshot = Snapshot {
            registry: Some(Registry {
                providers: rows.into(),
                ..Registry::default()
            }),
            ..Snapshot::default()
        };
        (
            super::super::providers(&snapshot),
            Target {
                id: "visible".into(),
                revision: "rendered-revision".into(),
            },
        )
    }

    fn row<'a>(providers: &'a [ProviderView], id: &str) -> &'a ProviderView {
        providers
            .iter()
            .find(|provider| provider.id == id)
            .expect("fixture provider")
    }

    #[test]
    fn an_advanced_edit_keeps_hidden_connection_values_and_checks_revision() {
        let snapshot = Snapshot {
            lossless_provider_scalars: true,
            registry: Some(Registry {
                providers: vec![ProviderRow {
                    id: "fixture".into(),
                    fields: [
                        (Key::Name, Cell::Private),
                        (Key::BaseUrl, Cell::Private),
                        (Key::MaxOutputTokens, Cell::Integer(4096)),
                    ]
                    .into(),
                    models: Vec::new(),
                }],
                ..Registry::default()
            }),
            ..Snapshot::default()
        };
        let providers = super::super::providers(&snapshot);
        let target = Target {
            id: "fixture".into(),
            revision: "r1".into(),
        };
        let draft = adapter::Draft::from([(Key::MaxOutputTokens, "8192".into())]);
        assert!(
            target
                .request_with_adapter(&providers, "r2", None, None, &draft)
                .is_none()
        );
        let request = target
            .request_with_adapter(&providers, "r1", None, None, &draft)
            .unwrap();
        let patch = serde_json::to_value(request).unwrap();
        assert_eq!(patch["revision"], "r1");
        assert_eq!(
            patch["edit"]["changes"][0]["row"]["fields"],
            json!({"max_output_tokens": {"type": "integer", "value": 8192}})
        );
    }

    #[test]
    fn patch_only_edits_the_visible_fields_at_their_rendered_revision() {
        let (providers, target) = providers_and_target();
        let request = target
            .request(
                &providers,
                "rendered-revision",
                Some(" Edited "),
                Some(" https://new.example.test/v1 "),
            )
            .unwrap();
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            json!({
                "action": "edit",
                "revision": "rendered-revision",
                "edit": {
                    "section": "providers",
                    "changes": [{
                        "row": {"original": "visible", "id": "visible",
                                "fields": {
                                    "name": {"type": "text", "value": "Edited"},
                                    "base_url": {"type": "text",
                                                 "value": "https://new.example.test/v1"}
                                }},
                        "models": [],
                    }],
                },
            })
        );
    }

    #[test]
    fn a_hidden_field_is_never_sent_even_when_the_editor_supplies_a_value() {
        let (providers, mut target) = providers_and_target();

        target.id = "name-only".into();
        let request = target
            .request(
                &providers,
                "rendered-revision",
                Some("Edited"),
                Some("https://hidden.example.test/v1"),
            )
            .unwrap();
        assert_eq!(
            serde_json::to_value(request).unwrap()["edit"]["changes"][0]["row"]["fields"],
            json!({"name": {"type": "text", "value": "Edited"}})
        );

        target.id = "url-only".into();
        let request = target
            .request(
                &providers,
                "rendered-revision",
                Some("Hidden"),
                Some("https://visible.example.test/v1"),
            )
            .unwrap();
        assert_eq!(
            serde_json::to_value(request).unwrap()["edit"]["changes"][0]["row"]["fields"],
            json!({"base_url": {"type": "text", "value": "https://visible.example.test/v1"}})
        );
    }

    #[test]
    fn unchanged_empty_and_stale_edits_never_produce_a_request() {
        let (providers, mut target) = providers_and_target();
        for (name, base_url) in [
            (Some(" Old "), Some(" https://models.example.test/v1 ")),
            (Some(""), Some("https://new.example.test/v1")),
            (Some("New"), Some("")),
            (None, None),
        ] {
            assert!(
                target
                    .request(&providers, "rendered-revision", name, base_url)
                    .is_none()
            );
        }
        assert!(
            target
                .request(
                    &providers,
                    "changed-revision",
                    Some("New"),
                    Some("https://new.example.test/v1")
                )
                .is_none()
        );
        target.revision.clear();
        assert!(
            target
                .request(
                    &providers,
                    "",
                    Some("New"),
                    Some("https://new.example.test/v1")
                )
                .is_none()
        );
    }

    #[test]
    fn private_missing_malformed_and_credential_endpoints_stay_uneditable() {
        let (providers, mut target) = providers_and_target();
        for id in ["private", "non-text", "missing", "unknown"] {
            target.id = id.to_owned();
            assert!(
                target
                    .request(
                        &providers,
                        "rendered-revision",
                        Some("New"),
                        Some("https://new.example.test/v1")
                    )
                    .is_none(),
                "{id} must not produce an edit"
            );
        }
        for id in [
            "malformed-url",
            "credential-url",
            "query-url",
            "fragment-url",
        ] {
            target.id = id.to_owned();
            let request = target
                .request(
                    &providers,
                    "rendered-revision",
                    Some("New"),
                    Some("https://new.example.test/v1"),
                )
                .unwrap();
            assert_eq!(
                serde_json::to_value(request).unwrap()["edit"]["changes"][0]["row"]["fields"],
                json!({"name": {"type": "text", "value": "New"}}),
                "{id} must edit only its visible name"
            );
        }
        assert!(visible_base_url(row(&providers, "malformed-url")).is_none());
        assert!(visible_base_url(row(&providers, "credential-url")).is_none());
        assert!(visible_base_url(row(&providers, "query-url")).is_none());
        assert!(visible_base_url(row(&providers, "fragment-url")).is_none());
        assert!(visible_base_url(row(&providers, "url-only")).is_some());
        assert!(editable(row(&providers, "name-only")));
        assert!(editable(row(&providers, "url-only")));
        assert!(!editable(row(&providers, "private")));
        assert!(!editable(row(&providers, "missing")));
    }

    #[test]
    fn the_signed_edit_serializes_exactly_the_changed_visible_cells() {
        let (providers, target) = providers_and_target();
        let request = target
            .request(
                &providers,
                "rendered-revision",
                None,
                Some("https://new.example.test/v1"),
            )
            .unwrap();
        assert_eq!(
            serde_json::to_string(&request).unwrap(),
            r#"{"action":"edit","revision":"rendered-revision","edit":{"section":"providers","changes":[{"row":{"original":"visible","id":"visible","fields":{"base_url":{"type":"text","value":"https://new.example.test/v1"}}},"models":[]}]}}"#
        );
    }

    #[test]
    fn replacement_endpoint_is_validated_before_any_change_is_sent() {
        let (providers, target) = providers_and_target();
        for endpoint in [
            "not a URL",
            "ftp://models.example.test/v1",
            "http://models.example.test/v1",
            "https://fixture:private@models.example.test/v1",
            "https://models.example.test/v1?key=private",
            "https://models.example.test/v1#private",
        ] {
            assert!(
                target
                    .request(
                        &providers,
                        "rendered-revision",
                        Some("New name"),
                        Some(endpoint)
                    )
                    .is_none()
            );
        }
        for endpoint in [
            "http://localhost:8080/v1",
            "http://127.0.0.1:8080/v1",
            "http://[::1]:8080/v1",
        ] {
            assert!(
                target
                    .request(&providers, "rendered-revision", None, Some(endpoint))
                    .is_some()
            );
        }
    }
}
