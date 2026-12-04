//! An ordered favorites draft belongs to one settings snapshot. Only a new
//! signed read can make a draft writable again after a revision conflict.
use ox_desk_core::settings_protocol::{
    Request,
    model::{Edit, Snapshot},
};
use std::collections::HashSet;

#[cfg(any(target_os = "ios", target_os = "android"))]
mod screen;
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) use screen::StarredModels;

struct Draft {
    revision: Option<String>,
    ordered: Vec<String>,
    catalog: Vec<String>,
}

impl Draft {
    fn from_snapshot(snapshot: Snapshot) -> Self {
        let mut draft = Self {
            revision: Some(snapshot.revisions.favorites),
            catalog: Vec::new(),
            ordered: snapshot.favorites,
        };
        draft.extend_catalog(draft.ordered.clone().into_iter().chain(snapshot.models));
        draft
    }

    fn extend_catalog(&mut self, aliases: impl IntoIterator<Item = String>) {
        let mut known: HashSet<_> = self.catalog.iter().cloned().collect();
        self.catalog.extend(
            aliases
                .into_iter()
                .filter(|alias| !alias.is_empty() && known.insert(alias.clone())),
        );
    }

    fn available(&self, query: &str) -> impl Iterator<Item = &str> {
        let needle = query.trim().to_lowercase();
        let starred: HashSet<_> = self.ordered.iter().map(String::as_str).collect();
        self.catalog
            .iter()
            .map(String::as_str)
            .filter(move |alias| {
                !starred.contains(alias)
                    && (needle.is_empty() || alias.to_lowercase().contains(&needle))
            })
    }

    fn add(&mut self, alias: &str) {
        let alias = alias.trim();
        if !alias.is_empty() && !self.ordered.iter().any(|starred| starred == alias) {
            self.ordered.push(alias.to_owned());
            self.extend_catalog([alias.to_owned()]);
        }
    }

    fn invalidate(&mut self) {
        self.revision = None;
    }

    fn save_request(&self) -> Option<Request> {
        Some(Request::Edit {
            revision: self.revision.clone()?,
            edit: Edit::Favorites {
                models: self.ordered.clone(),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::settings_protocol::model::Revisions;

    fn snapshot(revision: &str, ordered: &[&str], aliases: &[&str]) -> Snapshot {
        Snapshot {
            revisions: Revisions {
                favorites: revision.to_owned(),
                ..Revisions::default()
            },
            favorites: ordered.iter().map(|alias| (*alias).to_owned()).collect(),
            models: aliases.iter().map(|alias| (*alias).to_owned()).collect(),
            ..Snapshot::default()
        }
    }

    #[test]
    fn saving_requires_the_loaded_favorites_revision_including_a_missing_file() {
        let mut draft = Draft::from_snapshot(snapshot("", &[], &[]));
        draft.add("b/model");
        draft.add("a/model");
        let Some(Request::Edit {
            revision,
            edit: Edit::Favorites { models },
        }) = draft.save_request()
        else {
            panic!("first save should use the empty file revision");
        };
        assert_eq!(revision, "");
        assert_eq!(models, ["b/model", "a/model"]);

        draft.invalidate();
        draft.extend_catalog(["c/model".to_owned()]);
        assert!(draft.save_request().is_none());
        assert_eq!(draft.ordered, ["b/model", "a/model"]);

        let reloaded = Draft::from_snapshot(snapshot("new-revision", &["c/model"], &[]));
        let Some(Request::Edit {
            revision,
            edit: Edit::Favorites { models },
        }) = reloaded.save_request()
        else {
            panic!("a fresh settings snapshot permits another save");
        };
        assert_eq!(revision, "new-revision");
        assert_eq!(models, ["c/model"]);
    }

    #[test]
    fn catalog_search_deduplicates_and_preserves_exact_starred_aliases() {
        let mut draft = Draft::from_snapshot(snapshot(
            "rev",
            &["known/A"],
            &["KNOWN/B", "known/A", "other/C"],
        ));
        draft.extend_catalog(["KNOWN/B".to_owned(), "known/D".to_owned()]);
        assert_eq!(
            draft.available(" Known ").collect::<Vec<_>>(),
            ["KNOWN/B", "known/D"]
        );
        draft.add(" custom/alias ");
        draft.add("custom/alias");
        assert_eq!(draft.ordered, ["known/A", "custom/alias"]);
        draft.ordered.remove(1);
        assert_eq!(
            draft.available("CUSTOM").collect::<Vec<_>>(),
            ["custom/alias"]
        );
    }
}
