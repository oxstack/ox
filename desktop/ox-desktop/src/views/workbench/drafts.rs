use super::*;
use ox_desk_core::{conversation_drafts::DraftFile, host_protocol::Scope};
use sha2::{Digest, Sha256};
use std::io;

#[derive(Default)]
struct OpenPanes(Vec<WeakEntity<Workbench>>);
impl Global for OpenPanes {}

pub(crate) fn busy(cx: &App) -> bool {
    cx.try_global::<OpenPanes>().is_some_and(|panes| {
        panes.0.iter().filter_map(WeakEntity::upgrade).any(|pane| {
            let pane = pane.read(cx);
            pane.pending_draft.is_some()
                || pane.store.as_ref().is_some_and(Store::has_composer_input)
        })
    })
}

pub(super) fn track(cx: &mut Context<Workbench>) {
    let weak = cx.weak_entity();
    let panes = cx.default_global::<OpenPanes>();
    panes.0.retain(|p| p.upgrade().is_some());
    panes.0.push(weak);
    cx.on_app_quit(|pane, _| {
        pane.save_drafts();
        async {}
    })
    .detach();
    cx.on_release(|pane, _| pane.save_drafts()).detach();
}

pub(super) struct Saved {
    scope: Scope,
    identity: String,
    path: PathBuf,
}
impl Saved {
    pub(super) fn new(link: &HostLink, project: PathBuf, route: Route) -> Option<Self> {
        let scope = Scope { project, route };
        let host = link.remote().map(|h| (&h.id, h.pairing_id()));
        let id = serde_json::to_vec(&(host, &scope)).ok()?;
        let identity = format!("{:x}", Sha256::digest(id));
        let path = ox_desk_core::desktop_behavior::directory()?
            .join("drafts")
            .join(&identity);
        Some(Self {
            scope,
            identity,
            path,
        })
    }
    pub(super) fn restore(&self, store: &mut Store) -> io::Result<()> {
        let saved = DraftFile::load(&self.path, &self.identity)?;
        for draft in saved.for_scope(&self.scope) {
            store.edit(draft.thread(), draft.text().to_owned());
        }
        store.seed_applied_restores(
            saved
                .restored_for_scope(&self.scope)
                .map(|r| (r.thread().to_owned(), r.message().to_owned())),
        );
        Ok(())
    }
    fn save(&self, store: &Store) -> io::Result<()> {
        let mut saved = DraftFile::empty(&self.identity);
        saved.replace_scope(&self.scope, store.unsent_drafts());
        saved.replace_restored(&self.scope, store.applied_restores());
        if saved.is_empty() && saved.restored_len() == 0 {
            ox_desk_core::conversation_drafts::remove(&self.path)
        } else {
            saved.save(&self.path)
        }
    }
}

impl Workbench {
    pub(crate) fn schedule_draft_save(&mut self, cx: &mut Context<Self>) {
        self.draft_save = Some(cx.spawn(async move |pane, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(350))
                .await;
            let _ = pane.update(cx, |s, _| s.save_drafts());
        }));
    }
    pub(super) fn save_drafts(&self) {
        if let (Some(saved), Some(store)) = (&self.saved_drafts, &self.store)
            && let Err(error) = saved.save(store)
        {
            eprintln!("ox-desktop: could not save composer drafts: {error}");
        }
    }
}
