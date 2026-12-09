use super::{Pending, Store};
use crate::codex::request::Call;
use std::{io, path::PathBuf};
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Search {
    pub(super) version: u64,
    owner: Option<String>,
    query: Option<String>,
    pub(super) paths: Vec<PathBuf>,
    pub(super) error: Option<String>,
}
impl Store {
    /// Whether this store's native runtime speaks Codex's `fuzzyFileSearch` RPC.
    pub fn has_native_mention(&self) -> bool {
        !self.is_opencode() && self.command_caps(None).methods.contains("fuzzyFileSearch")
    }
    /// Whether this client may ask the host for file rows. A remote client
    /// relies on the capability the host projected for the open scope or
    /// selected session; a local store checks its native command schema.
    pub fn can_mention(&self) -> bool {
        self.remote().map_or_else(
            || self.has_native_mention(),
            |remote| {
                remote.scope_caps.iter().any(|cap| cap == "mention")
                    || self.selected().is_some_and(|id| remote.can(id, "mention"))
            },
        )
    }
    pub fn mention_matches(&self, id: Option<&str>, query: &str) -> (&[PathBuf], Option<&str>) {
        if self.mention.owner.as_deref() == id && self.mention.query.as_deref() == Some(query) {
            (&self.mention.paths, self.mention.error.as_deref())
        } else {
            (&[], None)
        }
    }
    /// Start or clear a host-backed workspace file search when the runtime has
    /// no native `fuzzyFileSearch` RPC. Returns the search version to resolve
    /// when a query needs scanning, or `None` when unchanged or cleared.
    pub fn begin_host_mention(&mut self, id: Option<&str>, query: Option<&str>) -> Option<u64> {
        if self.mention.owner.as_deref() == id && self.mention.query.as_deref() == query {
            return None;
        }
        let version = self.mention.version + 1;
        self.mention = Search {
            owner: id.map(str::to_owned),
            query: query.map(str::to_owned),
            version,
            ..Default::default()
        };
        if query.is_none() {
            self.changed.mark(crate::changed::Changed::NOTICE);
            return None;
        }
        Some(version)
    }
    /// Record the results of a host-backed workspace file search for `version`.
    pub fn apply_host_mention(&mut self, version: u64, result: Result<Vec<PathBuf>, String>) {
        if self.mention.version != version {
            return;
        }
        match result {
            Ok(paths) => {
                self.mention.paths = paths;
                self.mention.error = None;
            }
            Err(error) => {
                self.mention.paths.clear();
                self.mention.error = Some(error);
            }
        }
        self.changed.mark(crate::changed::Changed::NOTICE);
    }
    pub fn find_mention(&mut self, id: Option<&str>, query: Option<&str>) -> io::Result<()> {
        if self.remote().is_some() {
            return self.forward(crate::actions::Action::Mention(
                id.map(str::to_owned),
                query.map(str::to_owned),
            ));
        }
        if self.mention.owner.as_deref() == id && self.mention.query.as_deref() == query {
            return Ok(());
        }
        self.mention = Search {
            owner: id.map(str::to_owned),
            query: query.map(str::to_owned),
            version: self.mention.version + 1,
            ..Default::default()
        };
        if let Some(query) = query {
            self.request(
                Call::FindFile {
                    project: self.profile.project.clone(),
                    query: query.into(),
                },
                Pending::Mention(self.mention.version),
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        host_protocol::{Change, Cursor, Scope, Server},
        runtime::Runtime,
        store::Profile,
    };
    use serde_json::json;

    #[test]
    fn host_mention_search_applies_only_latest_version_and_clears_on_none() {
        let profile = Profile {
            project: PathBuf::from("/project"),
            route: Runtime::Claude.route(None),
            provider: "anthropic".into(),
        };
        let scope = Scope {
            project: profile.project.clone(),
            route: profile.route.clone(),
        };
        let mut store = Store::remote_client(profile, |_, _| Ok("req".into()));
        store
            .apply_host(Server::Delta {
                cursor: Cursor {
                    epoch: "e1".into(),
                    seq: 1,
                },
                scope: scope.clone(),
                changes: vec![Change::State {
                    connection: "ready".into(),
                    capabilities: vec!["start".into(), "mention".into()],
                    detail: json!({}),
                }],
            })
            .unwrap();
        assert!(store.can_mention());

        let v1 = store.begin_host_mention(None, Some("eng")).unwrap();
        let v2 = store.begin_host_mention(None, Some("engine")).unwrap();
        // Stale v1 result must not overwrite v2.
        store.apply_host_mention(v1, Ok(vec![PathBuf::from("stale.rs")]));
        assert_eq!(store.mention_matches(None, "engine"), (&[][..], None));

        store.apply_host_mention(v2, Ok(vec![PathBuf::from("src/engine.rs")]));
        assert_eq!(
            store.mention_matches(None, "engine"),
            (&[PathBuf::from("src/engine.rs")][..], None)
        );
        assert!(store.changed.surfaces() != 0);

        // Clearing resets matches and bumps version.
        assert!(store.begin_host_mention(None, None).is_none());
        assert_eq!(store.mention_matches(None, "engine"), (&[][..], None));

        // Replica receives mention updates through Change::State.
        store
            .apply_host(Server::Delta {
                cursor: Cursor {
                    epoch: "e1".into(),
                    seq: 1,
                },
                scope,
                changes: vec![Change::State {
                    connection: "ready".into(),
                    capabilities: vec!["start".into(), "mention".into()],
                    detail: json!({
                        "mention": {
                            "version": 9,
                            "owner": "ses_1",
                            "query": "main",
                            "paths": ["src/main.rs"],
                            "error": null
                        }
                    }),
                }],
            })
            .unwrap();
        assert_eq!(
            store.mention_matches(Some("ses_1"), "main"),
            (&[PathBuf::from("src/main.rs")][..], None)
        );
    }
}
