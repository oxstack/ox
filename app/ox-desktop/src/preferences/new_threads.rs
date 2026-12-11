//! The host's default route for new threads (`host_protocol::NEW_THREAD_ROUTE`): which
//! harness and billing a one-click New thread starts on. Shown only for a host that
//! stores one; without a default, New thread uses the route in use.
use super::Preferences;
use crate::appearance::{Palette, Step};
use gpui::{prelude::*, *};
use ox_desk_core::store::Route;

#[derive(Default)]
pub(super) struct NewThreads {
    /// The host's listing, once read. None until then or when the host lacks projects.
    pub defined: Option<crate::defined::Defined>,
    pub busy: bool,
    saved: bool,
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
                match result {
                    Ok(defined) => s.new_threads.defined = defined,
                    Err(e) => s.new_threads.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether this host shows the New threads page.
    pub(super) fn has_new_threads(&self) -> bool {
        self.new_threads
            .defined
            .as_ref()
            .is_some_and(|d| d.thread_default)
    }

    fn set_new_thread_route(&mut self, route: Option<Route>, cx: &mut Context<Self>) {
        if self.new_threads.busy {
            return;
        }
        let revision = self.new_threads.defined.as_ref().and_then(|d| d.revision);
        self.new_threads.busy = true;
        self.new_threads.saved = false;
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
                        s.new_threads.saved = true;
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
        let mut view = crate::kit::col()
            .gap_3()
            .child(super::layout::heading(p, "New threads"))
            .child(
            div()
                .text_size(p.text(Step::Ui))
                .text_color(rgb(p.muted))
                .child(
                    "The harness and billing a new thread starts on. Without a default, New thread uses the route you are using. You can change the route of any new thread before its first message, and choose another with New thread with….",
                ),
        );
        let Some(defined) = &self.new_threads.defined else {
            return view.child("Loading…");
        };
        let current = defined.new_thread_route.clone();
        let routes = crate::defined::thread_routes(defined);
        view = view.child(crate::kit::small(
            p,
            match &current {
                Some(route) if routes.iter().any(|(r, _)| r == route) => {
                    format!("Current default · {}", route.label())
                }
                Some(route) => format!(
                    "Current default · {} is unavailable. New thread asks which route to use.",
                    route.label()
                ),
                None => "No default".to_owned(),
            },
        ));
        let busy = self.new_threads.busy;
        let mut choices = div().flex().flex_wrap().gap_2();
        for (i, (route, default)) in routes.into_iter().enumerate() {
            choices = choices.child(super::rail::segmented_button(
                p,
                ("new-thread-route", i),
                route.label(),
                default,
                !busy && !default,
                cx.listener(move |s, _, _, cx| s.set_new_thread_route(Some(route.clone()), cx)),
            ));
        }
        choices = choices.child(super::rail::segmented_button(
            p,
            "new-thread-route-none",
            "No default",
            current.is_none(),
            !busy && current.is_some(),
            cx.listener(|s, _, _, cx| s.set_new_thread_route(None, cx)),
        ));
        view = view.child(super::layout::search_target(
            p,
            self.anchor_for(super::rail::SearchField::DefaultRoute),
            super::layout::field(p, "Default model", choices),
        ));
        if let Some((label, tone)) =
            super::rail::settings_save_pill(p, busy, self.new_threads.saved)
        {
            view = view.child(super::rail::settings_status_pill(p, label, tone));
        }
        if let Some(error) = &self.new_threads.error {
            view = view.child(crate::kit::banner_tone_dismiss(
                p,
                "default-route-error",
                "default-route-error-dismiss",
                p.error,
                error.clone(),
                cx.listener(|s, _, _, cx| {
                    s.new_threads.error = None;
                    s.new_threads.failed_route = None;
                    cx.notify();
                }),
            ));
        }
        let confirm = self.confirm_worktree_removal;
        view = view.child(super::layout::field(
            p,
            "Remove a worktree holding local files",
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(super::rail::segmented_button(
                    p,
                    "worktree-confirm-ask",
                    "Ask first",
                    confirm,
                    !confirm,
                    cx.listener(|s, _, _, cx| s.set_confirm_worktree_removal(true, cx)),
                ))
                .child(super::rail::segmented_button(
                    p,
                    "worktree-confirm-immediate",
                    "Remove immediately",
                    !confirm,
                    confirm,
                    cx.listener(|s, _, _, cx| s.set_confirm_worktree_removal(false, cx)),
                )),
        ));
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
        view
    }

    /// Ask before removing a worktree that holds uncommitted or ignored files.
    fn set_confirm_worktree_removal(&mut self, confirm: bool, cx: &mut Context<Self>) {
        self.confirm_worktree_removal = confirm;
        self.confirm_worktree_seq = self.confirm_worktree_seq.wrapping_add(1);
        let seq = self.confirm_worktree_seq;
        cx.notify();
        let reply = crate::workspace_state::save_confirm_worktree_removal_async(confirm);
        cx.spawn(async move |this, cx| {
            let result = reply.recv_async().await.unwrap_or_else(|_| {
                Err(std::io::Error::other(
                    "Desktop state writer stopped before saving worktree preference",
                ))
            });
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok(()) => {
                        s.confirm_worktree_persisted = confirm;
                        if s.confirm_worktree_seq == seq {
                            s.message.clear();
                            s.error = false;
                            s.local_error = None;
                        }
                    }
                    Err(e) if s.confirm_worktree_seq == seq => {
                        s.confirm_worktree_removal = s.confirm_worktree_persisted;
                        s.report_local_error(
                            e.to_string(),
                            "Desktop → Settings → New threads → Worktree removal",
                            cx,
                        );
                    }
                    Err(_) => return,
                }
                cx.notify();
            });
        })
        .detach();
    }
}
