//! Keep catalog lookups independent of the number of paged-in threads.
//! Display order belongs to the merged, cross-route list.
use super::ThreadRow;
use crate::codex::notice::Status;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
pub(super) enum PromptSource {
    FirstTurn,
    Live,
    History { oldest_page: bool },
}

pub(super) struct Catalog {
    pub(super) titles: crate::titles::Index,
    pub(super) rows: Vec<ThreadRow>,
    positions: HashMap<String, usize>,
    // True once the excerpt is the first known prompt. Stock previews always take precedence.
    inferred_previews: HashMap<String, bool>,
    // Child id to parent id, mirroring the store's lineage so a list refresh can keep workers
    // whose cwd is a project subdirectory. The first page only reports project-root rows.
    children: HashMap<String, String>,
    stamp: u64,
}

pub(super) fn fresh_stamp() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl Default for Catalog {
    fn default() -> Self {
        Self {
            titles: Default::default(),
            rows: Vec::new(),
            positions: HashMap::new(),
            inferred_previews: HashMap::new(),
            children: HashMap::new(),
            stamp: fresh_stamp(),
        }
    }
}

impl Catalog {
    pub(super) fn stamp(&self) -> u64 {
        self.stamp
    }
    pub(super) fn clear(&mut self) {
        *self = Self {
            titles: self.titles.clone(),
            children: std::mem::take(&mut self.children),
            ..Default::default()
        };
    }
    pub(super) fn get(&self, id: &str) -> Option<&ThreadRow> {
        self.rows.get(*self.positions.get(id)?)
    }
    pub(super) fn position(&self, id: &str) -> Option<usize> {
        self.positions.get(id).copied()
    }
    pub(super) fn get_mut(&mut self, id: &str) -> Option<&mut ThreadRow> {
        self.rows.get_mut(*self.positions.get(id)?)
    }
    pub(super) fn has_first_preview(&self, id: &str) -> bool {
        self.inferred_previews.get(id) != Some(&false)
    }
    pub(super) fn insert(&mut self, mut row: ThreadRow) {
        self.titles.decorate(&mut row);
        self.stamp = fresh_stamp();
        match self.positions.entry(row.id.clone()) {
            std::collections::hash_map::Entry::Vacant(pos) => {
                pos.insert(self.rows.len());
                self.rows.push(row);
            }
            std::collections::hash_map::Entry::Occupied(pos) => self.rows[*pos.get()] = row,
        }
    }
    /// Replace an existing row in place without bumping `self.stamp`, so callers
    /// that mark `Changed::catalog_row` can take the O(1) single-row projection path.
    /// Falls back to [`Self::insert`] if the row is not yet present.
    pub(super) fn replace_existing(&mut self, mut row: ThreadRow) -> bool {
        if let Some(&pos) = self.positions.get(&row.id) {
            self.titles.decorate(&mut row);
            self.rows[pos] = row;
            true
        } else {
            self.insert(row);
            false
        }
    }
    /// A late list/read can enrich a placeholder without undoing a live rename.
    fn merge_title(&mut self, source: &ThreadRow) -> bool {
        use crate::codex::history::nonblank;
        let Some(&index) = self.positions.get(&source.id) else {
            return false;
        };
        let row = &mut self.rows[index];
        // A selection restored from older layout files may precede its first stock list or read.
        let mut changed = source.updated_at > row.updated_at;
        row.updated_at = row.updated_at.max(source.updated_at);
        for (existing, incoming) in [
            (&mut row.name, &source.name),
            (&mut row.agent_nickname, &source.agent_nickname),
        ] {
            if existing.as_deref().and_then(nonblank).is_none()
                && let Some(value) = incoming.as_deref().and_then(nonblank)
            {
                *existing = Some(value.into());
                changed = true;
            }
        }
        if nonblank(&source.preview).is_some()
            && (self.inferred_previews.remove(&row.id).is_some()
                || nonblank(&row.preview).is_none())
        {
            row.preview.clone_from(&source.preview);
            changed = true;
        }
        changed
    }

    fn infer_preview<'a>(
        &mut self,
        id: &str,
        source: PromptSource,
        line: impl FnOnce() -> Option<&'a str>,
    ) -> bool {
        let Some(&index) = self.positions.get(id) else {
            return false;
        };
        let row = &mut self.rows[index];
        let can_refine = matches!(source, PromptSource::History { .. })
            && self.inferred_previews.get(id) == Some(&false);
        if !row.preview.trim().is_empty() && !can_refine {
            return false;
        }
        let Some(line) = line() else { return false };
        let excerpt = line.chars().take(120).collect::<String>();
        let known_first = matches!(
            source,
            PromptSource::FirstTurn | PromptSource::History { oldest_page: true }
        );
        self.inferred_previews.insert(id.into(), known_first);
        if row.preview == excerpt {
            return false;
        }
        row.preview = excerpt;
        true
    }

    pub(super) fn forget_child(&mut self, id: &str) {
        self.children.remove(id);
        self.remove(id);
    }
    pub(super) fn remove(&mut self, id: &str) {
        self.inferred_previews.remove(id);
        if let Some(pos) = self.positions.remove(id) {
            self.stamp = fresh_stamp();
            self.rows.swap_remove(pos);
            if let Some(row) = self.rows.get(pos) {
                *self.positions.get_mut(&row.id).unwrap() = pos;
            }
        }
    }
    pub(super) fn keep(&mut self, ids: &HashSet<String>) {
        // A child whose parent survives the listing is still described by its lineage, so keep it.
        let mut retained = ids.clone();
        if !self.children.is_empty() && !retained.is_empty() {
            loop {
                let before = retained.len();
                for (child, parent) in &self.children {
                    if retained.contains(parent) && self.positions.contains_key(child) {
                        retained.insert(child.clone());
                    }
                }
                if retained.len() == before {
                    break;
                }
            }
        }
        if self.rows.iter().all(|row| retained.contains(&row.id)) {
            return;
        }
        self.rows.retain(|row| retained.contains(&row.id));
        self.positions.clear();
        self.positions.reserve(self.rows.len());
        for (index, row) in self.rows.iter().enumerate() {
            self.positions.insert(row.id.clone(), index);
        }
        self.inferred_previews
            .retain(|id, _| self.positions.contains_key(id));
        self.stamp = fresh_stamp();
    }
}

impl super::Store {
    pub(super) fn sync_title(&mut self, source: &ThreadRow) {
        // A row restored for an ended thread has no model until discovery lists it.
        if let Some(model) = &source.model
            && let Some(row) = self.catalog.get_mut(&source.id)
            && row.model.is_none()
        {
            row.model = Some(model.clone());
            self.title_changed(&source.id);
        }
        if source.worker
            && let Some(row) = self.catalog.get_mut(&source.id)
            && !row.worker
        {
            row.worker = true;
            self.title_changed(&source.id);
        }
        if self.catalog.merge_title(source) {
            self.title_changed(&source.id);
        }
        if source.parent_thread_id.is_some()
            && let Some(row) = self.catalog.get_mut(&source.id)
            && row.parent_thread_id != source.parent_thread_id
        {
            row.parent_thread_id.clone_from(&source.parent_thread_id);
            self.record_lineage(source);
            self.title_changed(&source.id);
        }
    }
    fn title_changed(&mut self, id: &str) {
        self.catalog_revision += 1;
        self.changed.catalog_row(id);
    }
    pub(super) fn prompt_preview<'a>(
        &mut self,
        id: &str,
        source: PromptSource,
        line: impl FnOnce() -> Option<&'a str>,
    ) {
        if self.catalog.infer_preview(id, source, line) {
            self.title_changed(id);
        }
    }
    pub fn catalog_row(&self, id: &str) -> Option<&ThreadRow> {
        self.catalog.get(id)
    }

    pub(super) fn record_lineage(&mut self, row: &ThreadRow) {
        if let Some(parent) = &row.parent_thread_id {
            // A shared list contains children from other launch profiles as well.
            if row.model_provider == self.profile.provider
                && let Some(parent_alias) = self.authorized_models.get(parent)
            {
                let child_alias = row.model.as_ref().unwrap_or(parent_alias).clone();
                if self.same_model_route(&child_alias) {
                    self.authorized_models
                        .entry(row.id.clone())
                        .or_insert(child_alias);
                }
            }
            self.catalog.children.insert(row.id.clone(), parent.clone());
            self.child_threads
                .insert(row.id.clone(), (parent.clone(), row.cwd.clone()));
        }
    }
    pub(super) fn activity_status(&mut self, id: &str, status: Status) {
        if let Some(row) = self.catalog.get_mut(id) {
            row.status = Some(status);
            self.changed.catalog_row(id);
        }
    }
    pub(super) fn observed_row(&mut self, row: ThreadRow) {
        let known_parent = row.parent_thread_id.as_ref().is_some_and(|parent| {
            self.transcripts.get(parent).is_some_and(|t| t.verified)
                || self.child_threads.contains_key(parent)
        });
        if (row.cwd != self.profile.project
            && !(known_parent && row.cwd.starts_with(&self.profile.project)))
            || (!self.query.is_empty()
                && self.catalog.get(&row.id).is_none()
                && !row
                    .parent_thread_id
                    .as_ref()
                    .is_some_and(|p| self.catalog.get(p).is_some()))
        {
            return;
        }
        self.record_row(row);
    }

    pub(super) fn record_row(&mut self, mut row: ThreadRow) {
        if self.listing {
            self.created_while_listing.insert(row.id.clone());
        }
        if let Some(previous) = self.catalog.get(&row.id) {
            if row.parent_thread_id.is_none() {
                row.parent_thread_id.clone_from(&previous.parent_thread_id);
            }
            row.worker |= previous.worker;
            row.unread = previous.unread;
            row.activity_order = previous.activity_order;
            row.updated_at = previous.updated_at.max(row.updated_at);
            if row.model.is_none() {
                row.model.clone_from(&previous.model);
            }
            // A started notification or opening reply can arrive after a rename.
            if previous
                .name
                .as_deref()
                .and_then(crate::codex::history::nonblank)
                .is_some()
            {
                row.name.clone_from(&previous.name);
            }
            if row
                .agent_nickname
                .as_deref()
                .and_then(crate::codex::history::nonblank)
                .is_none()
            {
                row.agent_nickname.clone_from(&previous.agent_nickname);
            }
            if row.preview.trim().is_empty() {
                row.preview.clone_from(&previous.preview);
            } else {
                self.catalog.inferred_previews.remove(&row.id);
            }
        }
        self.record_lineage(&row);
        let id = row.id.clone();
        self.catalog_revision += 1;
        if self.catalog.replace_existing(row) {
            self.changed.catalog_row(&id);
        } else {
            self.changed.mark(crate::changed::Changed::THREADS);
        }
    }
}

pub(super) fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

impl super::Store {
    pub fn set_front(&mut self, front: bool) {
        self.front = front;
        if front && let Some(id) = &self.selected {
            if let Some(row) = self.catalog.get_mut(id) {
                row.unread = false;
            }
            if let Some(t) = self.transcripts.get_mut(id) {
                t.unread = false;
            }
        }
    }
    pub(super) fn catalog_activity(&mut self, activity: &crate::codex::activity::Activity) {
        use crate::codex::activity::Change;
        if let Change::Item { row, .. } = &activity.change
            && matches!(row.item, crate::transcript::item::Item::UserMessage { .. })
        {
            self.prompt_preview(&activity.thread, PromptSource::Live, || {
                row.item.user_prompt_line()
            });
        }
        let Some(row) = self.catalog.get_mut(&activity.thread) else {
            return;
        };
        let unread = !self.front || self.selected.as_ref() != Some(&activity.thread);
        if unread && !row.unread {
            row.unread = true;
            self.changed.catalog_row(&activity.thread);
        }
        let kind = match &activity.change {
            Change::TurnStarted => "active",
            Change::TurnCompleted { error: Some(_), .. } => "systemError",
            Change::TurnCompleted { error: None, .. } => "idle",
            _ => return,
        };
        row.status = Some(Status {
            kind: kind.into(),
            flags: Vec::new(),
        });
        let elapsed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        row.updated_at = elapsed.as_secs() as i64;
        row.activity_order = elapsed.as_nanos();
        self.catalog_revision += 1;
        self.changed.catalog_row(&activity.thread);
    }
}

#[cfg(test)]
#[path = "catalog_titles_tests.rs"]
mod title_tests;

#[cfg(test)]
mod keep_tests {
    use super::super::{Connection, Profile, Route, Store, ThreadRow};
    use crate::actions::Action;
    use crate::codex::{
        frame::{Frame, RequestId},
        history::ThreadPage,
        reply::Reply,
    };
    use crate::links::codex::{Launch, Link, LinkEvent};
    use serde_json::json;

    fn store() -> Store {
        let project = std::env::temp_dir();
        let link = Link::spawn(
            Launch {
                executable: "/bin/cat".into(),
                arguments: vec![],
                directory: project.clone(),
                path: "/usr/bin:/bin".into(),
            },
            |_| {},
        )
        .unwrap();
        let mut store = Store::open(
            Profile {
                project,
                route: Route::CODEX_SUBSCRIPTION,
                provider: "openai".into(),
            },
            link,
        )
        .unwrap();
        store.state = Connection::Ready;
        store
    }

    fn row(id: &str, cwd: std::path::PathBuf, parent: Option<&str>) -> ThreadRow {
        serde_json::from_value(json!({"id":id,"cwd":cwd,"modelProvider":"openai","parentThreadId":parent,"preview":""})).unwrap()
    }

    #[test]
    fn selecting_a_thread_while_connecting_queues_the_open() {
        let mut s = store();
        s.state = Connection::Connecting;
        s.record_row(row("early", std::env::temp_dir(), None));
        s.select("early").unwrap();
        assert!(s.notice().is_none());
        assert_eq!(s.selected(), Some("early"));
        assert!(s.transcript("early").unwrap().is_loading());
        s.connected().unwrap();
        assert!(s.queued_open.is_none());
        assert!(s.transcript("early").unwrap().is_loading());
    }

    #[test]
    fn late_more_threads_keeps_the_completed_catalog() {
        let mut s = store();
        let project = s.profile.project.clone();
        let reply = |s: &mut Store, id, next_cursor: Option<&str>| {
            s.apply(LinkEvent::Frame(Frame::Reply {
                id: RequestId::Number(s.seq),
                result: Ok(Reply::Threads(ThreadPage {
                    data: vec![row(id, project.clone(), None)],
                    next_cursor: next_cursor.map(str::to_owned),
                })),
            }));
        };

        s.connected().unwrap();
        reply(&mut s, "first", Some("next"));
        assert!(s.has_more());

        let first_request = s.seq;
        s.dispatch(Action::MoreThreads).unwrap();
        assert_eq!(s.seq, first_request + 1);
        reply(&mut s, "last", None);
        assert!(!s.has_more());

        let last_request = s.seq;
        s.dispatch(Action::MoreThreads).unwrap();
        assert_eq!(s.seq, last_request, "an exhausted catalog needs no request");
        assert_eq!(s.threads().len(), 2);
        assert!(s.catalog_row("first").is_some());
        assert!(s.catalog_row("last").is_some());

        s.dispatch(Action::SearchThreads("filtered".into()))
            .unwrap();
        assert_eq!(s.seq, last_request + 1);
        reply(&mut s, "filtered", None);
        assert_eq!(s.threads().len(), 1);
        assert!(s.catalog_row("filtered").is_some());
    }

    #[test]
    fn relist_keeps_a_known_worker_in_a_project_subdirectory() {
        let mut s = store();
        let project = std::env::temp_dir();
        let sub = project.join("sub");
        s.record_row(row("parent", project.clone(), None));
        s.record_lineage(&row("worker", sub.clone(), Some("parent")));
        s.record_row(row("worker", sub.clone(), Some("parent")));
        s.record_row(row("unrelated", sub.clone(), Some("gone")));
        s.record_lineage(&row("unrelated", sub.clone(), Some("gone")));
        s.record_row(row("unrelated", sub, Some("gone")));

        // A real refresh: the first page relists only the project-root parent.
        s.list_more().unwrap();
        let list = s.seq;
        s.created_while_listing.clear();
        s.apply(LinkEvent::Frame(Frame::Reply {
            id: RequestId::Number(list),
            result: Ok(Reply::Threads(ThreadPage {
                data: vec![row("parent", project, None)],
                next_cursor: None,
            })),
        }));

        assert!(s.catalog_row("parent").is_some());
        assert!(s.catalog_row("worker").is_some());
        assert!(s.catalog_row("unrelated").is_none());
    }

    #[test]
    fn a_catalog_refresh_preserves_worker_identity_and_a_learned_parent() {
        let mut s = store();
        let project = s.profile.project.clone();
        s.record_row(row("guardian", project.clone(), None));
        s.record_row(row("orphan", project.clone(), None));
        let mut orphan = row("orphan", project.clone(), None);
        orphan.worker = true;
        s.connected().unwrap();
        s.apply(LinkEvent::Frame(Frame::Reply {
            id: RequestId::Number(s.seq),
            result: Ok(Reply::Threads(ThreadPage {
                data: vec![row("guardian", project.clone(), Some("lead")), orphan],
                next_cursor: None,
            })),
        }));
        for id in ["guardian", "orphan"] {
            s.record_row(row(id, project.clone(), None));
        }
        let state = s.host_snapshot(&crate::host_protocol::Scope {
            project,
            route: Route::CODEX_SUBSCRIPTION,
        });
        let guardian = state
            .sessions
            .iter()
            .find(|row| row.id == "guardian")
            .unwrap();
        let orphan = state
            .sessions
            .iter()
            .find(|row| row.id == "orphan")
            .unwrap();
        assert_eq!(guardian.parent.as_deref(), Some("lead"));
        assert_eq!(orphan.detail["worker"], true);
        assert!(orphan.parent.is_none());
        assert!(orphan.capabilities.iter().any(|cap| cap == "open"));
        let mut cold = store();
        cold.select_from_catalog(s.catalog_row("orphan").unwrap().clone())
            .unwrap();
        assert_eq!(cold.selected(), Some("orphan"));
    }

    #[test]
    fn catalog_keep_retains_in_place_and_preserves_stamp_when_unchanged() {
        let project = std::path::PathBuf::from("/tmp/project");
        let mut cat = super::Catalog::default();
        cat.insert(row("parent", project.clone(), None));
        cat.insert(row("child", project.clone(), Some("parent")));
        cat.children.insert("child".into(), "parent".into());
        cat.insert(row("gone", project, None));
        let stamp_before = cat.stamp();

        // Keeping all rows is a no-op and does not spuriously bump the stamp.
        let all: std::collections::HashSet<String> =
            ["parent", "gone"].into_iter().map(String::from).collect();
        cat.keep(&all);
        assert_eq!(cat.stamp(), stamp_before);
        assert_eq!(cat.rows.len(), 3);

        // Dropping "gone" retains "parent" and its child, updates positions, and bumps stamp.
        let only_parent: std::collections::HashSet<String> =
            ["parent"].into_iter().map(String::from).collect();
        cat.keep(&only_parent);
        assert_ne!(cat.stamp(), stamp_before);
        assert_eq!(cat.rows.len(), 2);
        assert!(cat.get("parent").is_some());
        assert!(cat.get("child").is_some());
        assert!(cat.get("gone").is_none());
    }
}
