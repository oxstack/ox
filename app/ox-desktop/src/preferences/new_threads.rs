//! How new threads start on this host: the mode, for the whole host and for each
//! agent, and the default route (`host_protocol::NEW_THREAD_ROUTE`), which harness and
//! billing a one-click New thread starts on. A host that stores no route has only the
//! modes; without a default, New thread uses the route in use.
use super::rail::SearchField;
use super::{Page, Preferences};
use crate::appearance::Palette;
use gpui::{prelude::*, *};
use ox_desk_core::{host_policy::HostPolicy, store::Route};

#[derive(Default)]
pub(super) struct NewThreads {
    /// The host's listing, once read. None until then or when the host lacks projects.
    pub defined: Option<crate::defined::Defined>,
    pub loaded: bool,
    pub busy: bool,
    /// The mode this host starts every session in. None until it is read, and
    /// for a host that cannot say.
    pub policy: Option<HostPolicy>,
    failed_route: Option<Option<Route>>,
    pub error: Option<String>,
}

impl Preferences {
    /// Read the host's routes and default for new threads.
    pub(super) fn load_new_threads(&mut self, cx: &mut Context<Self>) {
        let link = self.link.clone();
        let task = cx.background_spawn(async move { link.defined_projects() });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.new_threads.loaded = true;
                match result {
                    Ok(defined) => s.new_threads.defined = defined,
                    Err(e) => s.new_threads.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Read the mode this host starts sessions in.
    pub(super) fn load_starting_mode(&mut self, cx: &mut Context<Self>) {
        let host = self.link.remote().cloned();
        let task = cx
            .background_spawn(async move { super::hosts::starting_mode(host.as_ref(), None).ok() });
        cx.spawn(async move |this, cx| {
            let policy = task.await;
            let _ = this.update(cx, |s, cx| {
                s.new_threads.policy = policy;
                cx.notify();
            });
        })
        .detach();
    }

    fn set_starting_mode(&mut self, policy: HostPolicy, cx: &mut Context<Self>) {
        if self.new_threads.busy || self.new_threads.policy == Some(policy) {
            return;
        }
        self.new_threads.busy = true;
        self.saved = false;
        self.notices.clear(Page::NewThreads);
        cx.notify();
        let host = self.link.remote().cloned();
        let task = cx.background_spawn(async move {
            super::hosts::starting_mode(host.as_ref(), Some(policy)).map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.new_threads.busy = false;
                match result {
                    Ok(policy) => {
                        s.new_threads.policy = Some(policy);
                        s.saved = true;
                    }
                    Err(e) => s.report(
                        Page::NewThreads,
                        Err(format!("Could not change the starting mode: {e}")),
                        "",
                        cx,
                    ),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_new_thread_route(&mut self, route: Option<Route>, cx: &mut Context<Self>) {
        if self.new_threads.busy {
            return;
        }
        let revision = self.new_threads.defined.as_ref().and_then(|d| d.revision);
        self.new_threads.busy = true;
        self.saved = false;
        self.new_threads.failed_route = None;
        self.new_threads.error = None;
        let attempted = route.clone();
        let link = self.link.clone();
        let task = cx.background_spawn(async move {
            link.edit_project(crate::defined::set_thread_route(route), revision)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.new_threads.busy = false;
                match result {
                    Ok(edited) => {
                        s.saved = true;
                        if let Some(defined) = &mut s.new_threads.defined {
                            defined.take(&edited);
                        }
                    }
                    Err(e) => {
                        s.new_threads.error = Some(e.to_string());
                        s.new_threads.failed_route = Some(attempted);
                        // A stale refusal means another device changed it: read it again.
                        s.load_new_threads(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn new_threads_page(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let modes = self.starting_modes(p, cx);
        let view = crate::kit::col().gap_4();
        if !self.new_threads.loaded {
            return view.child("Loading…").child(modes);
        }
        view.children(self.default_route(p, cx)).child(modes)
    }

    /// The mode the host starts every session in, then each agent's own.
    fn starting_modes(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let policy = self.new_threads.policy;
        let mut view = crate::kit::col()
            .gap_3()
            .child(super::layout::section(p, "Starting mode"));
        if let Some(current) = policy {
            let mut choices = crate::kit::row().flex_wrap().gap_1();
            for (index, choice) in HostPolicy::ALL.into_iter().enumerate() {
                choices = choices.child(super::rail::segmented_button(
                    p,
                    ("starting-mode", index),
                    choice.choice_label(),
                    current == choice,
                    !self.new_threads.busy,
                    cx.listener(move |s, _, _, cx| s.set_starting_mode(choice, cx)),
                ));
            }
            view = view
                .child(self.target(
                    p,
                    SearchField::StartingMode,
                    super::layout::field(p, "Every agent", choices),
                ))
                .child(crate::kit::small(p, current.precedence()));
        }
        let behavior = match self.host_behavior(p, cx) {
            Ok(behavior) => behavior,
            Err(waiting) => return view.child(waiting),
        };
        let overridden = policy.is_some_and(HostPolicy::overrides_agents);
        view.child(
            self.agent_starts(p, behavior, cx)
                .when(overridden, |rows| rows.opacity(0.55)),
        )
        .child(super::layout::section(p, "Workers"))
        .child(self.target(
            p,
            SearchField::WorkerRequests,
            self.worker_requests(p, behavior, cx),
        ))
    }

    /// The default route, for a host that stores one.
    fn default_route(&self, p: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let error = self.new_threads.error.clone();
        let defined = self
            .new_threads
            .defined
            .as_ref()
            .filter(|defined| defined.thread_default);
        if defined.is_none() && error.is_none() {
            return None;
        }
        let mut view = crate::kit::col().gap_3();
        let busy = self.new_threads.busy;
        if let Some(defined) = defined {
            let current = defined.new_thread_route.clone();
            let routes = crate::defined::thread_routes(defined);
            if let Some(route) = current
                .as_ref()
                .filter(|route| !routes.iter().any(|(r, _)| r == *route))
            {
                view = view.child(crate::kit::small(
                    p,
                    format!(
                        "{} is the default but is unavailable. New thread asks which route to use.",
                        route.label()
                    ),
                ));
            }
            let mut choices = crate::kit::row().flex_wrap().gap_1();
            for (i, (route, default)) in routes.into_iter().enumerate() {
                choices = choices.child(super::rail::segmented_button(
                    p,
                    ("new-thread-route", i),
                    route.label(),
                    default,
                    !busy,
                    cx.listener(move |s, _, _, cx| s.set_new_thread_route(Some(route.clone()), cx)),
                ));
            }
            choices = choices.child(super::rail::segmented_button(
                p,
                "new-thread-route-none",
                "No default",
                current.is_none(),
                !busy,
                cx.listener(|s, _, _, cx| s.set_new_thread_route(None, cx)),
            ));
            view = view
                .child(self.target(
                    p,
                    SearchField::DefaultRoute,
                    super::layout::field(p, "Default model", choices),
                ))
                .child(crate::kit::small(
                    p,
                    "The harness and billing a new thread starts on. Without a default, New thread uses the route you are using. You can change the route of any new thread before its first message.",
                ));
        }
        if let Some(error) = error {
            view = view.child(crate::kit::banner_tone_dismiss(
                p,
                "default-route-error",
                "default-route-error-dismiss",
                p.error,
                error,
                cx.listener(|s, _, _, cx| {
                    s.new_threads.error = None;
                    s.new_threads.failed_route = None;
                    cx.notify();
                }),
            ));
        }
        if let Some(route) = self.new_threads.failed_route.clone() {
            view = view.child(crate::kit::button(
                p,
                "retry-default-route",
                "Retry save",
                false,
                !busy,
                cx.listener(move |s, _, _, cx| s.set_new_thread_route(route.clone(), cx)),
            ));
        }
        Some(view)
    }

    /// The prompt before a worktree with local files is removed, beside the
    /// other prompts this desktop can show.
    pub(super) fn worktree_removal(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let confirm = self.confirm_worktree_removal;
        super::layout::field(
            p,
            SearchField::WorktreeRemoval.label(),
            crate::kit::row()
                .flex_wrap()
                .gap_1()
                .child(super::rail::segmented_button(
                    p,
                    "worktree-confirm-ask",
                    "Ask first",
                    confirm,
                    true,
                    cx.listener(|s, _, _, cx| s.set_confirm_worktree_removal(true, cx)),
                ))
                .child(super::rail::segmented_button(
                    p,
                    "worktree-confirm-immediate",
                    "Remove immediately",
                    !confirm,
                    true,
                    cx.listener(|s, _, _, cx| s.set_confirm_worktree_removal(false, cx)),
                )),
        )
    }

    /// Ask before removing a worktree that holds uncommitted or ignored files.
    fn set_confirm_worktree_removal(&mut self, confirm: bool, cx: &mut Context<Self>) {
        self.confirm_worktree_removal = confirm;
        self.confirm_worktree_seq = self.confirm_worktree_seq.wrapping_add(1);
        let seq = self.confirm_worktree_seq;
        self.begin_side_save(Page::Behavior, cx);
        let reply = crate::workspace_state::save_confirm_worktree_removal_async(confirm);
        cx.spawn(async move |this, cx| {
            let result = reply.recv_async().await.unwrap_or_else(|_| {
                Err(std::io::Error::other(
                    "Desktop state writer stopped before saving worktree preference",
                ))
            });
            let _ = this.update(cx, |s, cx| {
                s.side_saves -= 1;
                cx.notify();
                match result {
                    Ok(()) => {
                        s.confirm_worktree_persisted = confirm;
                        s.saved = s.confirm_worktree_seq == seq;
                    }
                    Err(e) if s.confirm_worktree_seq == seq => {
                        s.confirm_worktree_removal = s.confirm_worktree_persisted;
                        s.report_local_error(
                            Page::Behavior,
                            e.to_string(),
                            "Desktop → Settings → Appearance & input → Worktree removal",
                            cx,
                        );
                    }
                    Err(_) => {}
                }
            });
        })
        .detach();
    }
}
