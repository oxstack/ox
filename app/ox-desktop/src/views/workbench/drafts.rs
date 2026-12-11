use super::*;
use ox_desk_core::{conversation_drafts::DraftFile, host_protocol::Scope};
use sha2::{Digest, Sha256};
use std::io;

#[derive(Default)]
struct OpenPanes(Vec<WeakEntity<Workbench>>);
impl Global for OpenPanes {}

const ACTIVE_TYPING_GRACE: std::time::Duration = std::time::Duration::from_secs(8);

/// Why this desktop window should defer an update restart right now, if at all.
/// Text drafts are persisted to disk and restored on relaunch, so idle text
/// drafts never block an update; only unsent image attachments, in-flight sends,
/// or active typing during an automatic background restart pause it.
pub(crate) fn block_reason(cx: &App, automatic: bool) -> Option<&'static str> {
    // A focused window may be reading a transcript or editing a settings field
    // outside the composer. A background restart can wait for focus to leave OX.
    if automatic && cx.active_window().is_some() {
        return Some("Desktop window in use");
    }
    if crate::terminal::has_live_panel(cx) {
        return Some("local terminal session");
    }
    let panes = cx.try_global::<OpenPanes>()?;
    let mut unsent_image = false;
    let mut active_typing = false;
    for pane in panes.0.iter().filter_map(WeakEntity::upgrade) {
        let pane = pane.read(cx);
        if pane.pending_draft.is_some() || pane.store.as_ref().is_some_and(Store::has_pending_turn)
        {
            return Some("pending message send");
        }
        if pane.store.as_ref().is_some_and(Store::has_unsent_images) {
            unsent_image = true;
        }
        if automatic
            && pane
                .last_draft_edit
                .is_some_and(|at| at.elapsed() < ACTIVE_TYPING_GRACE)
        {
            active_typing = true;
        }
    }
    if unsent_image {
        Some("unsent image attachment")
    } else if active_typing {
        Some("active typing in composer")
    } else {
        None
    }
}

pub(crate) fn save_all(cx: &App) -> io::Result<()> {
    if let Some(panes) = cx.try_global::<OpenPanes>() {
        for pane in panes.0.iter().filter_map(WeakEntity::upgrade) {
            pane.read(cx).write_drafts()?;
        }
    }
    Ok(())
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
        self.last_draft_edit = Some(Instant::now());
        self.draft_save = Some(cx.spawn(async move |pane, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(350))
                .await;
            let _ = pane.update(cx, |s, _| s.save_drafts());
        }));
    }
    fn write_drafts(&self) -> io::Result<()> {
        if let (Some(saved), Some(store)) = (&self.saved_drafts, &self.store) {
            saved.save(store)?;
        }
        Ok(())
    }

    pub(super) fn save_drafts(&self) {
        if let Err(error) = self.write_drafts() {
            eprintln!("ox-desktop: could not save composer drafts: {error}");
        }
    }
}
