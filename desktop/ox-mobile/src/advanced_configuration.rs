use ox_desk_core::settings_protocol::{Document, Request};

#[cfg(any(target_os = "ios", target_os = "android"))]
mod screen;
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) use screen::AdvancedConfiguration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reload {
    Conflict,
    Saved,
}

/// The exact signed snapshot the editor opened. A conflict freezes saves
/// until the operator reloads a fresh projection.
struct Draft {
    document: Document,
    reload: Option<Reload>,
}

impl Draft {
    fn new(document: Document) -> Self {
        Self {
            document,
            reload: None,
        }
    }

    fn require_reload(&mut self, reason: Reload) {
        self.reload = Some(reason);
    }

    fn request(&self, text: &str) -> Option<Request> {
        (self.reload.is_none() && text != self.document.text).then(|| Request::SaveAdvanced {
            id: self.document.id.clone(),
            revision: self.document.revision.clone(),
            original: self.document.text.clone(),
            text: text.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(revision: &str, text: &str) -> Document {
        Document {
            id: "codeox.toml".into(),
            title: "Providers & search".into(),
            revision: revision.into(),
            text: text.into(),
        }
    }

    #[test]
    fn an_explicit_save_keeps_the_exact_projected_base_and_edited_text() {
        let original = "[providers.synthetic]\r\nname = \"Demo\"\r\n";
        let draft = Draft::new(document("", original));
        assert!(draft.request(original).is_none());
        let edited = "  # formatting is intentional\n";
        let Some(Request::SaveAdvanced {
            id,
            revision,
            original: base,
            text,
        }) = draft.request(edited)
        else {
            panic!("editing one loaded document should permit saving it");
        };
        assert_eq!(id, "codeox.toml");
        assert_eq!(revision, "");
        assert_eq!(base, original);
        assert_eq!(text, edited);
        assert!(
            draft.request("").is_some(),
            "the host decides if an empty edit is valid"
        );
    }

    #[test]
    fn a_conflict_requires_a_fresh_projection_before_another_save() {
        let mut stale = Draft::new(document("old-revision", "# old draft"));
        stale.require_reload(Reload::Conflict);
        assert!(stale.request("# local changes").is_none());
        assert_eq!(stale.document.text, "# old draft");

        let reloaded = Draft::new(document("fresh-revision", "# host edit"));
        let Some(Request::SaveAdvanced {
            revision, original, ..
        }) = reloaded.request("# edits to refreshed document")
        else {
            panic!("a fresh document should permit another save");
        };
        assert_eq!(revision, "fresh-revision");
        assert_eq!(original, "# host edit");

        let mut saved = reloaded;
        saved.require_reload(Reload::Saved);
        assert!(saved.request("# edit after save").is_none());
    }
}
