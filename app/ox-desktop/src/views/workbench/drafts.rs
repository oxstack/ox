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
    crate::workspace_state::flush_writes();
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
    /// Monotonic generation bumped on every non-empty snapshot so an in-flight
    /// background deletion from an earlier generation cannot mask a newer draft.
    generation: std::cell::Cell<u64>,
    stash_pending: std::cell::Cell<bool>,
    /// Stores the `generation` for which on-disk deletion succeeded (or an
    /// empty file was loaded). Updated only after deletion succeeds.
    empty_at: std::sync::Arc<std::sync::atomic::AtomicU64>,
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
            generation: std::cell::Cell::new(1),
            stash_pending: std::cell::Cell::new(false),
            empty_at: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        })
    }
    pub(super) fn load_handle(&self) -> (PathBuf, String) {
        (self.path.clone(), self.identity.clone())
    }
    pub(super) fn apply_loaded(&self, store: &mut Store, saved: DraftFile) {
        if saved.is_empty() && saved.restored_len() == 0 {
            self.empty_at
                .store(self.generation.get(), std::sync::atomic::Ordering::Release);
            return;
        }
        self.bump_generation();
        for draft in saved.for_scope(&self.scope) {
            store.edit(draft.thread(), draft.text().to_owned());
        }
        store.seed_applied_restores(
            saved
                .restored_for_scope(&self.scope)
                .map(|r| (r.thread().to_owned(), r.message().to_owned())),
        );
    }
    fn bump_generation(&self) -> u64 {
        let next = self.generation.get().wrapping_add(1).max(1);
        self.generation.set(next);
        next
    }
    fn snapshot(&self, store: &Store) -> Option<(PathBuf, Option<DraftFile>, u64)> {
        let mut saved = DraftFile::empty(&self.identity);
        saved.replace_scope(&self.scope, store.unsent_drafts());
        saved.replace_restored(&self.scope, store.applied_restores());
        if saved.is_empty() && saved.restored_len() == 0 {
            let generation = self.generation.get();
            if self.empty_at.load(std::sync::atomic::Ordering::Acquire) == generation {
                return None;
            }
            Some((self.path.clone(), None, generation))
        } else {
            let generation = self.bump_generation();
            Some((self.path.clone(), Some(saved), generation))
        }
    }
    fn stash(&self, store: &Store) -> ox_desk_core::mentions::PromptStash {
        let mut stash = ox_desk_core::mentions::PromptStash::default();
        stash.set_identity(&self.identity);
        stash.replace(&self.scope, store.stash_entries());
        stash
    }
    fn save(&self, store: &Store) -> io::Result<()> {
        self.stash(store).save(&self.path.with_extension("stash"))?;
        let Some((path, drafts, generation)) = self.snapshot(store) else {
            return Ok(());
        };
        match drafts {
            Some(saved) => saved.save(&path),
            None => {
                ox_desk_core::conversation_drafts::remove(&path)?;
                self.empty_at
                    .store(generation, std::sync::atomic::Ordering::Release);
                Ok(())
            }
        }
    }
    fn save_background(&self, store: &Store) {
        let path = self.path.with_extension("stash");
        let stash = self.stash(store);
        // A write may still be waiting in the same batch when Clear is clicked.
        let pending = self.stash_pending.replace(!stash.is_empty());
        if !stash.is_empty() || pending || path.exists() {
            crate::workspace_state::save_stash(path, stash);
        }
        if let Some((path, drafts, generation)) = self.snapshot(store) {
            let on_removed = drafts
                .is_none()
                .then(|| (std::sync::Arc::clone(&self.empty_at), generation));
            crate::workspace_state::save_draft_file(path, drafts, on_removed);
        }
    }
}

impl Workbench {
    pub(crate) fn schedule_draft_save(&mut self, cx: &mut Context<Self>) {
        self.last_draft_edit = Some(Instant::now());
        self.draft_save_gen = self.draft_save_gen.wrapping_add(1);
        let generation = self.draft_save_gen;
        self.draft_save = Some(cx.spawn(async move |pane, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(350))
                .await;
            let _ = pane.update(cx, |s, _| {
                if let (Some(saved), Some(store)) = (&s.saved_drafts, &s.store) {
                    saved.save_background(store);
                }
                if s.draft_save_gen == generation {
                    s.draft_save = None;
                }
            });
        }));
    }
    fn write_drafts(&self) -> io::Result<()> {
        if let (Some(saved), Some(store)) = (&self.saved_drafts, &self.store) {
            saved.save(store)?;
        }
        Ok(())
    }

    pub(super) fn save_drafts(&self) {
        crate::workspace_state::flush_writes();
        if let Err(error) = self.write_drafts() {
            eprintln!("ox-desktop: could not save composer drafts: {error}");
        }
    }
}
