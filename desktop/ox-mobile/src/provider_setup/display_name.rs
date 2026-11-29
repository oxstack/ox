//! Build the one allowed provider change from its rendered registry row.

use super::ProviderView;
use ox_desk_core::settings_protocol::{
    Request,
    model::{Cell, Edit, Key, ProviderEdit, RowEdit},
};

pub(crate) fn visible_name(provider: &ProviderView) -> Option<&str> {
    // A missing projection may be redacted or malformed. Only a host's
    // visible text proves a value we can safely edit in this form.
    provider
        .name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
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
            .find(|provider| provider.id == self.id && visible_name(provider).is_some())
    }

    pub(crate) fn request(
        &self,
        providers: &[ProviderView],
        revision: &str,
        name: &str,
    ) -> Option<Request> {
        let old = visible_name(self.current(providers, revision)?)?;
        let name = name.trim();
        if name.is_empty() || name == old.trim() {
            return None;
        }
        Some(Request::Edit {
            revision: self.revision.clone(),
            edit: Edit::Providers {
                changes: vec![ProviderEdit {
                    row: RowEdit {
                        original: Some(self.id.clone()),
                        id: Some(self.id.clone()),
                        fields: [(Key::Name, Some(Cell::Text(name.to_owned())))].into(),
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
            ("visible", Some(Cell::Text("Old".into()))),
            ("private", Some(Cell::Private)),
            ("non-text", Some(Cell::Integer(123))),
            ("missing", None),
        ]
        .map(|(id, name)| ProviderRow {
            id: id.into(),
            fields: name.map(|name| (Key::Name, name)).into_iter().collect(),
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

    #[test]
    fn patch_only_edits_the_visible_display_name_at_its_rendered_revision() {
        let (providers, target) = providers_and_target();
        for (input, expected) in [(" Edited ", "Edited"), ("visible", "visible")] {
            let request = target
                .request(&providers, "rendered-revision", input)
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
                                    "fields": {"name": {"type": "text", "value": expected}}},
                            "models": [],
                        }],
                    },
                })
            );
        }
        assert!(
            target
                .request(&providers, "rendered-revision", " Old ")
                .is_none()
        );
        assert!(
            target
                .request(&providers, "rendered-revision", " ")
                .is_none()
        );
    }

    #[test]
    fn protected_missing_and_stale_rows_never_produce_an_edit() {
        let (providers, mut target) = providers_and_target();
        for id in ["private", "non-text", "missing", "unknown"] {
            target.id = id.to_owned();
            assert!(
                target
                    .request(&providers, "rendered-revision", "New")
                    .is_none()
            );
        }
        target.id = "visible".into();
        assert!(
            target
                .request(&providers, "changed-revision", "New")
                .is_none()
        );
        assert!(target.request(&providers, "", "New").is_none());
        target.revision.clear();
        assert!(target.request(&providers, "", "New").is_none());
    }
}
