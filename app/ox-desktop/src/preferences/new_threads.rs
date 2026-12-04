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
        self.new_threads.error = None;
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
                        if let Some(defined) = &mut s.new_threads.defined {
                            defined.take(&edited);
                        }
                    }
                    Err(e) => {
                        s.new_threads.error = Some(e.to_string());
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
        let mut view = div().flex().flex_col().gap_3().child(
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
        view = view.child(div().child(match &current {
            Some(route) if routes.iter().any(|(r, _)| r == route) => {
                format!("Default: {}", route.label())
            }
            Some(route) => format!(
                "Default: {} · not available on this host now. New thread asks which route to use.",
                route.label()
            ),
            None => "No default".to_owned(),
        }));
        let busy = self.new_threads.busy;
        let mut choices = div().flex().flex_wrap().gap_2();
        for (i, (route, default)) in routes.into_iter().enumerate() {
            let label = if default {
                format!("✓ {}", route.label())
            } else {
                route.label()
            };
            choices = choices.child(crate::kit::button(
                p,
                ("new-thread-route", i),
                label,
                false,
                !busy && !default,
                cx.listener(move |s, _, _, cx| s.set_new_thread_route(Some(route.clone()), cx)),
            ));
        }
        choices = choices.child(crate::kit::button(
            p,
            "new-thread-route-none",
            if current.is_none() {
                "✓ No default"
            } else {
                "No default"
            },
            false,
            !busy && current.is_some(),
            cx.listener(|s, _, _, cx| s.set_new_thread_route(None, cx)),
        ));
        view = view.child(choices);
        if let Some(error) = &self.new_threads.error {
            view = view.child(div().text_color(rgb(p.error)).child(error.clone()));
        }
        view
    }
}
