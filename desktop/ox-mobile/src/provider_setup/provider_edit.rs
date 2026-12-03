//! Build the one allowed provider change from its rendered registry row.
//!
//! The phone edits only fields the host already projected as visible text.
//! A missing value may be redacted, malformed or absent, so it stays on the
//! host. The typed `Edit` request carries only the changed visible fields and
//! leaves the provider ID, protocol, options, models and credentials alone.

use super::ProviderView;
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
    let base_url = provider
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())?;
    let url = Url::parse(base_url).ok()?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    Some(base_url)
}

pub(crate) fn editable(provider: &ProviderView) -> bool {
    visible_name(provider).is_some() || visible_base_url(provider).is_some()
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

    pub(crate) fn request(
        &self,
        providers: &[ProviderView],
        revision: &str,
        name: Option<&str>,
        base_url: Option<&str>,
    ) -> Option<Request> {
        let provider = self.current(providers, revision)?;
        // A visible field must stay non-empty: this form replaces values and
        // never clears a provider's name or endpoint.
        if visible_name(provider).is_some() && name.is_some_and(|value| value.trim().is_empty()) {
            return None;
        }
        if visible_base_url(provider).is_some()
            && base_url.is_some_and(|value| value.trim().is_empty())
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
            concat!(
                r#"{"action":"edit","revision":"rendered-revision","edit":{"section":"providers","changes":[{"row":{"original":"visible","id":"visible","fields":{"base_url":{"type":"text","value":"https://new.example.test/v1"}}},"models":[]}]}}"#
            )
        );
    }
}
