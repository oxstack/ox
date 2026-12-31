//! Defined projects in the sidebar: pinning and editing from a group header or a thread,
//! and taking the host's answer.
use super::*;
use ox_desk_core::host_protocol::{HookApprovalPrompt, Project, ProjectEdit};
use std::path::Path;

pub(super) struct PendingWorktreeThread {
    pub source: PathBuf,
    pub route: Option<Route>,
    pub operation_id: String,
    pub hooks: Vec<HookApprovalPrompt>,
    pub focus: FocusHandle,
}

impl Host {
    /// The defined project that owns `folder` on this host, when the host defines projects.
    pub(super) fn defined_owner(&self, folder: &Path) -> Option<&Project> {
        let defined = self.discovery.defined.as_ref()?;
        ox_desk_core::projects::owner(&defined.projects, folder)
    }

    /// Let this host's workbenches read the project rules the sidebar knows.
    pub(super) fn publish_defined(&self, cx: &mut App) {
        let host = self.link.remote().map(|h| h.id.clone());
        let known = &mut cx.default_global::<crate::defined::Known>().0;
        match &self.discovery.defined {
            Some(defined) => {
                known.insert(host, defined.clone());
            }
            None => {
                known.remove(&host);
            }
        }
    }

    /// Take the projects the host reported after an edit made anywhere in this window,
    /// unless a newer listing is already held.
    pub(crate) fn take_defined(&mut self, edited: &crate::defined::Edited, cx: &mut Context<Self>) {
        self.discovery.defined_request = self.discovery.defined_request.wrapping_add(1);
        if let Some(defined) = &mut self.discovery.defined
            && defined.take(edited)
        {
            self.publish_defined(cx);
            self.discovery.revision += 1;
            self.fleet_tree.revision = u64::MAX;
            cx.notify();
        }
    }

    /// Read the defined projects again: the phone or another window may have changed them.
    pub(super) fn refresh_defined(&mut self, cx: &mut Context<Self>) {
        if self.discovery.defined.is_none() {
            return;
        }
        self.discovery.defined_request = self.discovery.defined_request.wrapping_add(1);
        let request = self.discovery.defined_request;
        let link = self.link.clone();
        let task = cx.background_spawn(async move { link.defined_projects() });
        cx.spawn(async move |this, cx| {
            if let Ok(Some(defined)) = task.await {
                let _ = this.update(cx, |s, cx| {
                    if s.discovery.defined_request == request
                        && crate::defined::take_listing(&mut s.discovery.defined, Some(defined))
                    {
                        s.publish_defined(cx);
                        s.discovery.revision += 1;
                        s.fleet_tree.revision = u64::MAX;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// Send an edit to this host. The answer updates this sidebar and the Projects page;
    /// a refusal shows the host's sentence in the sidebar message.
    pub(super) fn edit_defined(&mut self, edit: ProjectEdit, cx: &mut Context<Self>) {
        let link = self.link.clone();
        let revision = self.discovery.defined.as_ref().and_then(|d| d.revision);
        let task = cx.background_spawn(async move { link.edit_project(edit, revision) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            match result {
                Ok(edited) => Self::share_defined(&this, edited, cx),
                Err(error) => {
                    let _ = this.update(cx, |s, cx| {
                        // A stale refusal means another client edited first: read again.
                        s.refresh_defined(cx);
                        s.message = Some(error.to_string());
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// Show an edit's answer in this window's sidebar, Projects page and fleet tree.
    fn share_defined(this: &WeakEntity<Self>, edited: crate::defined::Edited, cx: &mut AsyncApp) {
        let Ok((workspace, host)) = this.read_with(cx, |s, _| {
            (s.workspace.clone(), s.link.remote().map(|h| h.id.clone()))
        }) else {
            return;
        };
        let shared = workspace.as_ref().is_some_and(|ws| {
            ws.update(cx, |ws, cx| ws.defined_changed(&host, &edited, cx))
                .is_ok()
        });
        if !shared {
            let _ = this.update(cx, |s, cx| s.take_defined(&edited, cx));
        }
    }

    /// Start a thread outside every project: the host makes a folder for it, and it opens
    /// as any chosen folder does, on the route in use.
    pub(super) fn new_thread(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.new_thread_in(None, None, w, cx);
    }

    /// Start a thread in the given folder or a new scratch folder on `chosen`, or the route
    /// `defined::standard_thread_route` picks. When none is usable, ask instead
    /// of starting.
    pub(super) fn new_thread_in(
        &mut self,
        project: Option<PathBuf>,
        chosen: Option<Route>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_thread(project, chosen, None, false, w, cx);
    }

    pub(crate) fn send_error_report(
        &mut self,
        report: ox_desk_core::error_report::ErrorReport,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_thread(
            report.project().map(PathBuf::from),
            None,
            Some(report),
            false,
            w,
            cx,
        );
    }

    fn start_thread(
        &mut self,
        project: Option<PathBuf>,
        chosen: Option<Route>,
        report: Option<ox_desk_core::error_report::ErrorReport>,
        scoped: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if report.is_some() && self.error_report_opening {
            return;
        }
        let route = match chosen {
            Some(route) => route,
            None => {
                let in_use = self.panes[self.active].read(cx).route.clone();
                match self.standard_new_thread_route(Some(&in_use)) {
                    crate::defined::ThreadRoute::Start(route) => route,
                    crate::defined::ThreadRoute::Ask { unavailable } => {
                        self.discovery.thread_ask = Some(discovery::ThreadRouteAsk {
                            project,
                            scoped,
                            unavailable,
                            report,
                        });
                        self.reveal_sidebar(w, cx);
                        cx.notify();
                        return;
                    }
                }
            }
        };
        self.discovery.thread_ask = None;
        if let Some(report) = report {
            self.error_report_opening = true;
            let link = self.link.clone();
            let task = cx.background_spawn(async move {
                let path = match project {
                    Some(path) => path,
                    None => link.new_scratch()?,
                };
                let host = link.host_info().ok().flatten();
                Ok::<_, std::io::Error>((path, host))
            });
            cx.spawn_in(w, async move |this, cx| {
                let result = task.await;
                let _ = this.update_in(cx, |s, w, cx| {
                    s.error_report_opening = false;
                    match result {
                        Ok((path, host)) => {
                            let prompt = report.prompt(
                                Some((crate::version::VERSION, std::env::consts::OS)),
                                host.as_ref(),
                            );
                            s.open(path, route, w, cx);
                            s.panes[s.active].update(cx, |pane, cx| {
                                pane.start_error_report(prompt, w, cx);
                            });
                        }
                        Err(error) => s.message = Some(error.to_string()),
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        if let Some(project) = project {
            self.close_drawer(w, cx);
            if scoped {
                self.new_project_draft(project, route, w, cx);
            } else {
                self.request_project_draft(project, route, w, cx);
            }
            return;
        }
        let link = self.link.clone();
        let task = cx.background_spawn(async move { link.new_scratch() });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, w, cx| match result {
                Ok(path) => {
                    s.close_drawer(w, cx);
                    s.new_project_draft(path, route, w, cx);
                }
                Err(e) => {
                    s.message = Some(e.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn start_scoped_thread(
        &mut self,
        folder: PathBuf,
        route: Option<Route>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A project that starts new sessions in a worktree does so from every entry
        // point, not only the sidebar's "+". A checkout this flow already made is
        // opened as it is when the chosen route reaches here.
        let isolated = folder
            .parent()
            .and_then(|parent| parent.file_name())
            .is_some_and(|name| name == ".worktrees");
        let worktree = !isolated
            && self
                .discovery
                .defined
                .as_ref()
                .and_then(|d| ox_desk_core::projects::owner(&d.projects, &folder))
                .is_some_and(|p| {
                    p.new_session == Some(ox_desk_core::host_protocol::SessionStart::Worktree)
                });
        if worktree {
            self.start_worktree_thread(folder, route, w, cx);
            return;
        }
        let scope = self.navigator.project.clone();
        let link = self.link.clone();
        let verify_remote = link.remote().is_some() && self.discovery.defined.is_some();
        let task = cx.background_spawn({
            let folder = folder.clone();
            async move {
                if verify_remote {
                    link.check_project(&folder).map(|directory| {
                        directory
                            .checkouts
                            .iter()
                            .any(|checkout| checkout.path == folder)
                    })
                } else {
                    Ok(if link.remote().is_some() {
                        folder.is_absolute()
                    } else {
                        folder.is_dir()
                    })
                }
            }
        });
        cx.spawn_in(w, async move |this, cx| {
            let available = task.await;
            let _ = this.update_in(cx, |s, w, cx| {
                if s.navigator.project != scope {
                    return;
                }
                match available {
                    Ok(true) => {
                        if s.navigator_owns_folder(&folder) {
                            s.start_thread(Some(folder), route, None, true, w, cx);
                        }
                    }
                    Ok(false) if s.navigator_folder().as_ref() == Some(&folder) => {
                        s.navigator.missing_folder = Some(folder);
                    }
                    Ok(false) => {
                        s.message = Some(format!("Folder unavailable: {}", folder.display()))
                    }
                    Err(error) => s.message = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Make a worktree on the host and open a draft in it, keeping the chosen route.
    fn start_worktree_thread(
        &mut self,
        source: PathBuf,
        route: Option<Route>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let op_id = uuid::Uuid::new_v4().to_string();
        self.start_worktree_thread_with_hooks(source, route, op_id, Vec::new(), false, w, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn start_worktree_thread_with_hooks(
        &mut self,
        source: PathBuf,
        route: Option<Route>,
        operation_id: String,
        approved_hooks: Vec<String>,
        skip_hooks: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending_worktree_start.take().is_some() {
            self.end_overlay(w, cx);
        }
        let link = self.link.clone();
        let scope = self.navigator.project.clone();
        let retry_source = source.clone();
        let retry_route = route.clone();
        let retry_op = operation_id.clone();
        let task = cx.background_spawn(async move {
            link.new_worktree_with_hooks(
                &source,
                None,
                approved_hooks,
                skip_hooks,
                Some(operation_id),
            )
        });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, w, cx| {
                if s.navigator.project != scope {
                    return;
                }
                match result {
                    Ok(crate::platform::WorktreeCreateOutcome::Created(path)) => {
                        s.start_thread(Some(path), route, None, true, w, cx);
                    }
                    Ok(crate::platform::WorktreeCreateOutcome::ApprovalRequired(hooks)) => {
                        s.close_drawer(w, cx);
                        s.begin_overlay(w, cx);
                        let focus = cx.focus_handle();
                        w.focus(&focus, cx);
                        s.pending_worktree_start = Some(PendingWorktreeThread {
                            source: retry_source,
                            route: retry_route,
                            operation_id: retry_op,
                            hooks,
                            focus,
                        });
                    }
                    Err(error) => s.message = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn cancel_pending_worktree_start(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.pending_worktree_start.take().is_some() {
            self.end_overlay(w, cx);
        }
    }

    pub(super) fn worktree_hook_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pending = self.pending_worktree_start.as_ref()?;
        let p = Palette::get(cx);
        let sha256s: Vec<String> = pending.hooks.iter().map(|h| h.sha256.clone()).collect();
        let approve_source = pending.source.clone();
        let approve_route = pending.route.clone();
        let approve_op = pending.operation_id.clone();
        let skip_source = pending.source.clone();
        let skip_route = pending.route.clone();
        let skip_op = pending.operation_id.clone();
        let focus = pending.focus.clone();

        let hook_cards = pending.hooks.iter().map(|pr| {
            col()
                .gap(px(SPACE_XS))
                .p(px(SPACE_S))
                .rounded(px(crate::kit::CONTROL_RADIUS))
                .border_1()
                .border_color(rgb(p.line))
                .bg(rgb(p.bg))
                .child(
                    div()
                        .text_size(p.text(Step::Ui))
                        .font_weight(FontWeight::SEMIBOLD)
                        .whitespace_normal()
                        .text_color(rgb(p.fg))
                        .child(format!("{} · {}", pr.label, pr.command_display)),
                )
                .child(
                    div()
                        .text_size(p.text(Step::Meta))
                        .whitespace_normal()
                        .text_color(rgb(p.muted))
                        .child(format!("SHA-256: {}", pr.sha256)),
                )
                .when_some(pr.script_excerpt.clone(), |card, excerpt| {
                    card.child(
                        div()
                            .pt(px(2.))
                            .text_size(p.text(Step::Meta))
                            .whitespace_normal()
                            .text_color(rgb(p.muted))
                            .child(excerpt),
                    )
                })
        });

        Some(
            div()
                .id("host-worktree-hook-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .bg(black().opacity(0.58))
                .flex()
                .justify_center()
                .items_start()
                .py(px(32.))
                .px_2()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|s, _, w, cx| s.cancel_pending_worktree_start(w, cx)),
                )
                .child(
                    col()
                        .id("host-worktree-hook-approval")
                        .track_focus(&focus)
                        .w_full()
                        .max_w(px(620.))
                        .max_h((window.viewport_size().height - px(112.)).max(px(180.)))
                        .overflow_y_scroll()
                        .p(px(crate::kit::SPACE_L))
                        .gap(px(SPACE_M))
                        .bg(rgb(p.panel))
                        .border_1()
                        .border_color(rgb(p.warning))
                        .rounded(px(crate::kit::OVERLAY_RADIUS))
                        .shadow_lg()
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            row()
                                .flex_shrink_0()
                                .justify_between()
                                .items_center()
                                .child(
                                    crate::kit::micro_label(p, "REPOSITORY HOOK APPROVAL")
                                        .text_color(rgb(p.warning)),
                                )
                                .child(crate::kit::icon_button(
                                    p,
                                    "close-host-worktree-hook-approval",
                                    "×",
                                    "Close",
                                    cx.listener(|s, _, w, cx| {
                                        s.cancel_pending_worktree_start(w, cx)
                                    }),
                                )),
                        )
                        .child(small(
                            p,
                            "Approve the exact SHA-256 script content before creating this worktree and starting the session.",
                        ))
                        .children(hook_cards)
                        .child(
                            row()
                                .flex_wrap()
                                .gap(px(SPACE_S))
                                .child(button(
                                    p,
                                    "host-worktree-hook-approve",
                                    "Approve SHA-256 & start",
                                    true,
                                    true,
                                    cx.listener(move |s, _, w, cx| {
                                        s.start_worktree_thread_with_hooks(
                                            approve_source.clone(),
                                            approve_route.clone(),
                                            approve_op.clone(),
                                            sha256s.clone(),
                                            false,
                                            w,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(button(
                                    p,
                                    "host-worktree-hook-skip",
                                    "Skip hooks",
                                    false,
                                    true,
                                    cx.listener(move |s, _, w, cx| {
                                        s.start_worktree_thread_with_hooks(
                                            skip_source.clone(),
                                            skip_route.clone(),
                                            skip_op.clone(),
                                            Vec::new(),
                                            true,
                                            w,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(button(
                                    p,
                                    "host-worktree-hook-cancel",
                                    "Cancel",
                                    false,
                                    true,
                                    cx.listener(|s, _, w, cx| {
                                        s.cancel_pending_worktree_start(w, cx)
                                    }),
                                )),
                        ),
                )
                .into_any_element(),
        )
    }

    /// The route a fresh thread starts on: the host default, then the current
    /// or last standard agent route, then the first offered subscription route
    /// that can run OX workers (`defined::standard_thread_route`).
    pub(super) fn standard_new_thread_route(
        &self,
        current: Option<&Route>,
    ) -> crate::defined::ThreadRoute {
        let last = self
            .recent
            .recent
            .first()
            .map(|r| r.runtime.route(r.api_model.clone()));
        let (default, offered) = self
            .discovery
            .defined
            .as_ref()
            .map_or((None, &[][..]), |d| {
                (d.new_thread_route.as_ref(), d.routes.as_slice())
            });
        crate::defined::standard_thread_route(default, offered, current, last.as_ref())
    }

    /// The routes a new thread can start on, the default marked, and with a host that
    /// stores one, the choice of default.
    fn thread_route_menu(
        host: WeakEntity<Self>,
        routes: Vec<(Route, bool)>,
        alternate: Option<discovery::ThreadRouteAsk>,
        defaults: (bool, bool),
        mut menu: gpui_component::menu::PopupMenu,
        window: &mut Window,
        cx: &mut Context<gpui_component::menu::PopupMenu>,
    ) -> gpui_component::menu::PopupMenu {
        let (thread_default, has_default) = defaults;
        for (route, default) in &routes {
            let (h, r, alternate) = (host.clone(), route.clone(), alternate.clone());
            let label = if *default {
                format!("{} · default", route.label())
            } else {
                route.label()
            };
            menu = menu.item(crate::kit::menu_item(label).on_click(move |_, w, cx| {
                let _ = h.update(cx, |s, cx| {
                    if let Some(ask) = alternate.clone().or_else(|| s.discovery.thread_ask.take()) {
                        if ask.scoped
                            && let Some(folder) = ask.project
                        {
                            s.start_scoped_thread(folder, Some(r.clone()), w, cx);
                        } else {
                            s.start_thread(ask.project, Some(r.clone()), ask.report, false, w, cx);
                        }
                    }
                });
            }));
        }
        if !thread_default {
            return menu;
        }
        menu.separator().submenu(
            "Use as default for new threads",
            window,
            cx,
            move |mut sub, _, _| {
                for (route, default) in &routes {
                    let (h, r) = (host.clone(), route.clone());
                    sub = sub.item(
                        crate::kit::menu_item(route.label())
                            .checked(*default)
                            .on_click(move |_, _, cx| {
                                let _ = h.update(cx, |s, cx| {
                                    s.edit_defined(
                                        crate::defined::set_thread_route(Some(r.clone())),
                                        cx,
                                    )
                                });
                            }),
                    );
                }
                let h = host.clone();
                sub.separator().item(
                    crate::kit::menu_item("No default")
                        .checked(!has_default)
                        .on_click(move |_, _, cx| {
                            let _ = h.update(cx, |s, cx| {
                                s.edit_defined(crate::defined::set_thread_route(None), cx)
                            });
                        }),
                )
            },
        )
    }

    /// A "New thread with…" control that opens `thread_route_menu`.
    fn new_thread_with(
        &self,
        p: Palette,
        id: &'static str,
        label: &'static str,
        alternate: Option<discovery::ThreadRouteAsk>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        use gpui_component::menu::DropdownMenu as _;
        let defined = self.discovery.defined.as_ref()?;
        let enabled = defined
            .routes
            .iter()
            .any(|r| ox_desk_core::projects::validate_thread_route(r).is_ok());
        let host = cx.weak_entity();
        Some(
            crate::kit::toolbar_button(p, id, label, enabled, |_, _, _| {})
                .px(px(SPACE_XS))
                .dropdown_menu(move |menu, window, cx| {
                    // Only materialize the route list when the menu actually opens.
                    let Some(view) = host.upgrade() else {
                        return menu;
                    };
                    let Some(defined) = view.read(cx).discovery.defined.as_ref() else {
                        return menu;
                    };
                    let (thread_default, has_default) =
                        (defined.thread_default, defined.new_thread_route.is_some());
                    Self::thread_route_menu(
                        host.clone(),
                        crate::defined::thread_routes(defined),
                        alternate.clone(),
                        (thread_default, has_default),
                        menu,
                        window,
                        cx,
                    )
                })
                .into_any_element(),
        )
    }

    pub(super) fn browse_projects_action(&self, p: Palette) -> Option<AnyElement> {
        if self.navigator.project.is_some() {
            return None;
        }
        let workspace = self.workspace.clone()?;
        Some(
            crate::kit::toolbar_button(
                p,
                "browse-projects",
                "Browse projects",
                true,
                move |_, w, cx| {
                    let _ = workspace.update(cx, |s, cx| s.browse_from_navigator(true, w, cx));
                },
            )
            .into_any_element(),
        )
    }

    /// Keep the launch controls directly on Home, including in All hosts.
    pub(super) fn launch_actions(&self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let defined = self.discovery.defined.as_ref()?;
        let mut line = row()
            .w_full()
            .flex_wrap()
            .justify_between()
            .gap(px(SPACE_XS));
        if self.navigator.project.is_none() {
            line = line.child(
                crate::kit::toolbar_button(
                    p,
                    "new-defined-project",
                    "New project",
                    true,
                    cx.listener(|s, _, _, cx| s.open_project_editor(None, Vec::new(), cx)),
                )
                .px(px(SPACE_XS)),
            );
        }
        if self.discovery.thread_ask.is_none() {
            let folder = self.navigator_folder();
            let scoped = self.navigator.project.is_some();
            let target = (folder.is_some() || (!scoped && defined.scratch)).then_some(
                discovery::ThreadRouteAsk {
                    project: folder,
                    scoped,
                    unavailable: None,
                    report: None,
                },
            );
            if let Some(target) = target {
                line = line.children(self.new_thread_with(
                    p,
                    "new-with-route",
                    "New thread with…",
                    Some(target),
                    cx,
                ));
            }
        }
        Some(line.into_any_element())
    }

    pub(super) fn defined_notice(
        &self,
        p: Palette,
        gutter: Pixels,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let defined = self.discovery.defined.as_ref()?;
        let notice = crate::defined::notice(defined, &self.discovery.repair);
        if self.discovery.thread_ask.is_none() && notice.is_none() {
            return None;
        }
        // New thread found no usable route: say why and let the person choose.
        let line = match &self.discovery.thread_ask {
            Some(ask) => col()
                .child(
                    div().px(gutter).pt(px(SPACE_XS)).child(crate::kit::small(
                        p,
                        match &ask.unavailable {
                            Some(route) => format!(
                                "The default for new threads, {}, is not available on this host. Choose a route for the new thread.",
                                route.label()
                            ),
                            None => "Choose a route for the new thread.".to_owned(),
                        },
                    )),
                )
                .child(
                    row()
                        .gap(px(SPACE_XS))
                        .px(gutter)
                        .children(self.new_thread_with(p, "ask-thread-route", "Choose route…", None, cx))
                        .child(crate::kit::toolbar_button(
                            p,
                            "cancel-thread-route",
                            "Cancel",
                            true,
                            cx.listener(|s, _, _, cx| {
                                s.discovery.thread_ask = None;
                                cx.notify();
                            }),
                        )),
                ),
            None => col(),
        };
        // Until the host can read its projects file, every session shows as outside a
        // project; say why, and offer the repair here too: without paired hosts this
        // window has no Projects page.
        let Some(notice) = notice else {
            return Some(line.into_any_element());
        };
        let sentence = notice.sentence.clone();
        Some(
            col()
                .child(line)
                .child(div().px(gutter).pt(px(SPACE_XS)).child(
                    crate::views::project_editor::repair_notice(
                        p,
                        "sidebar",
                        &notice,
                        None,
                        cx.listener(|s, _, _, cx| s.repair_projects(cx)),
                        cx.listener(move |s, _, _, cx| {
                            s.discovery.repair.dismiss_notice(sentence.clone());
                            cx.notify();
                        }),
                    ),
                ))
                .into_any_element(),
        )
    }

    /// Ask this host to repair its unreadable projects file, then read its projects again.
    pub(super) fn repair_projects(&mut self, cx: &mut Context<Self>) {
        if !self.discovery.repair.start() {
            return;
        }
        cx.notify();
        let link = self.link.clone();
        let revision = self.discovery.defined.as_ref().and_then(|d| d.revision);
        let task = cx
            .background_spawn(async move { link.edit_project(crate::defined::repair(), revision) });
        cx.spawn(async move |this, cx| {
            match task.await {
                Ok(edited) => {
                    let _ = this.update(cx, |s, _| {
                        s.discovery.repair.finish(Ok(edited.notes.clone()))
                    });
                    Self::share_defined(&this, edited, cx);
                }
                Err(e) => {
                    let _ = this.update(cx, |s, _| s.discovery.repair.finish(Err(e.to_string())));
                }
            }
            // The listing says whether the file reads now.
            let _ = this.update(cx, |s, cx| {
                s.refresh_defined(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn defined_project_menu(
        &self,
        id: &str,
        folders: &[PathBuf],
        proj_pinned: bool,
        proj_color: Option<AccentColor>,
        cx: &Context<Self>,
    ) -> crate::kit::RowMenuBuilder {
        let host = cx.weak_entity();
        let (menu_id, menu_folders) = (id.to_owned(), folders.to_vec());
        let active_project = &self.panes[self.active].read(cx).project;
        let active_folder = folders
            .iter()
            .any(|f| ox_desk_core::projects::contains(f, active_project))
            .then(|| active_project.clone());

        let scoped =
            self.navigator.project.as_ref() == Some(&crate::defined::Group::Project(id.to_owned()));
        std::rc::Rc::new(move |mut menu, window, cx| {
            let new_in = active_folder
                .clone()
                .or_else(|| menu_folders.first().cloned());
            let h = host.clone();
            menu = menu.item(crate::kit::menu_item("New session in project").on_click(
                move |_, window, cx| {
                    let _ = h.update(cx, |s, cx| {
                        let Some(new_in) = &new_in else { return };
                        if scoped {
                            s.start_navigator_thread(window, cx);
                        } else {
                            let route = s.recent.route(new_in);
                            s.request_project_draft(new_in.clone(), route, window, cx);
                        }
                    });
                },
            ));
            let (h, pid) = (host.clone(), menu_id.clone());
            menu = menu.item(
                crate::kit::menu_item(if proj_pinned {
                    "Unpin project"
                } else {
                    "Pin project"
                })
                .on_click(move |_, _, cx| {
                    let _ = h.update(cx, |s, cx| {
                        let edit = s
                            .discovery
                            .defined
                            .as_ref()
                            .and_then(|d| d.find(&pid))
                            .map(|p| crate::defined::pin(p, !proj_pinned));
                        if let Some(edit) = edit {
                            s.edit_defined(edit, cx);
                        }
                    });
                }),
            );
            let (h, pid) = (host.clone(), menu_id.clone());
            menu = menu.item(
                crate::kit::menu_item("Edit project…").on_click(move |_, _, cx| {
                    let _ = h.update(cx, |s, cx| {
                        let project = s
                            .discovery
                            .defined
                            .as_ref()
                            .and_then(|d| d.find(&pid))
                            .cloned();
                        if project.is_some() {
                            s.open_project_editor(project, Vec::new(), cx);
                        }
                    });
                }),
            );
            let (h, pid) = (host.clone(), menu_id.clone());
            menu = menu.item(
                crate::kit::menu_item("Routines").on_click(move |_, window, cx| {
                    let _ = h.update(cx, |s, cx| {
                        if let Some(project) = s
                            .discovery
                            .defined
                            .as_ref()
                            .and_then(|defined| defined.find(&pid))
                            .cloned()
                        {
                            s.open_routines(Some(project), window, cx);
                        }
                    });
                }),
            );
            let (h, pid, pf) = (host.clone(), menu_id.clone(), menu_folders.clone());
            menu = menu.submenu("Project colour", window, cx, move |mut sub, _, _| {
                for choice in AccentColor::ALL
                    .into_iter()
                    .map(Some)
                    .chain(std::iter::once(None))
                {
                    let (h, pid, pf) = (h.clone(), pid.clone(), pf.clone());
                    if choice.is_none() {
                        sub = sub.separator();
                    }
                    sub = sub.item(
                        crate::kit::menu_item(choice.map_or("No colour", |c| c.label()))
                            .checked(proj_color == choice)
                            .on_click(move |_, _, cx| {
                                let _ = h.update(cx, |s, cx| {
                                    s.sidebar.set_defined_color(&pid, &pf, choice);
                                    s.save_sidebar(cx);
                                });
                            }),
                    );
                }
                sub
            });
            menu = menu.separator();
            for (label, delta) in [("Move project up", -1), ("Move project down", 1)] {
                let (h, pid) = (host.clone(), menu_id.clone());
                menu = menu.item(crate::kit::menu_item(label).on_click(move |_, _, cx| {
                    let _ = h.update(cx, |s, cx| {
                        let ordered = s.ordered_defined();
                        s.sidebar.step_defined_order(&ordered, &pid, delta);
                        s.save_sidebar(cx);
                    });
                }));
            }
            menu
        })
    }

    /// Defined project groups as rendered, for Move up and Move down.
    pub(super) fn ordered_defined(&self) -> Vec<(String, Vec<PathBuf>)> {
        let mut shortcuts = self
            .catalog
            .iter()
            .filter_map(|entry| match entry {
                CatalogEntry::ProjectShortcut(project) => {
                    let crate::defined::Group::Project(id) = &project.scope else {
                        return None;
                    };
                    let folders = &self.discovery.defined.as_ref()?.find(id)?.folders;
                    Some((id.clone(), folders.clone()))
                }
                _ => None,
            })
            .peekable();
        if shortcuts.peek().is_some() {
            return shortcuts.collect();
        }
        self.catalog
            .iter()
            .filter_map(|entry| match entry {
                CatalogEntry::Defined { id, folders, .. } => Some((id.clone(), folders.clone())),
                _ => None,
            })
            .collect()
    }

    /// Open the project editor for a defined project, or for a new one with `folders`.
    pub(super) fn open_project_editor(
        &mut self,
        project: Option<Project>,
        folders: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let Some(defined) = &self.discovery.defined else {
            return;
        };
        let host = self.link.remote().map(|h| h.id.clone());
        let target = crate::views::project_editor::Target {
            link: self.link.clone(),
            host_name: self
                .link
                .remote()
                .map_or_else(|| "This computer".to_owned(), |h| h.name.clone()),
            routes: defined.routes.clone(),
            worker_rules: defined.worker_rules,
            read_worker_commands: defined.read_worker_commands,
            worktrees: defined.worktrees,
            others: defined.projects.clone(),
            revision: defined.revision,
        };
        let workspace = self.workspace.clone();
        let this = cx.weak_entity();
        let saved = move |edited: &crate::defined::Edited, cx: &mut App| {
            let shared = workspace.as_ref().is_some_and(|ws| {
                ws.update(cx, |ws, cx| ws.defined_changed(&host, edited, cx))
                    .is_ok()
            });
            if !shared {
                let _ = this.update(cx, |s, cx| s.take_defined(edited, cx));
            }
        };
        let mode = match project {
            Some(project) => crate::views::project_editor::Mode::Edit(Box::new(project)),
            None => crate::views::project_editor::Mode::New(folders),
        };
        self.message = crate::views::project_editor::open(target, mode, saved, cx).err();
        cx.notify();
    }

    /// The context menu entries an unassigned thread gets for the folder it ran in.
    pub(super) fn unassigned_menu(
        mut menu: gpui_component::menu::PopupMenu,
        host: WeakEntity<Self>,
        folder: PathBuf,
        projects: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<gpui_component::menu::PopupMenu>,
    ) -> gpui_component::menu::PopupMenu {
        let make = host.clone();
        let made = folder.clone();
        menu = menu.separator().item(
            crate::kit::menu_item("Make project from this folder").on_click(move |_, _, cx| {
                let _ = make.update(cx, |s, cx| {
                    s.edit_defined(crate::defined::from_folder(&made), cx)
                });
            }),
        );
        if projects.is_empty() {
            return menu;
        }
        menu.submenu("Add folder to project", window, cx, move |mut sub, _, _| {
            for (id, name) in &projects {
                let host = host.clone();
                let folder = folder.clone();
                let id = id.clone();
                sub = sub.item(
                    crate::kit::menu_item(name.clone()).on_click(move |_, _, cx| {
                        let _ =
                            host.update(cx, |s, cx| {
                                let edit =
                                    s.discovery.defined.as_ref().and_then(|d| d.find(&id)).map(
                                        |p| {
                                            crate::defined::add_folders(
                                                p,
                                                std::slice::from_ref(&folder),
                                            )
                                        },
                                    );
                                match edit {
                                    Some(Ok(edit)) => s.edit_defined(edit, cx),
                                    Some(Err(error)) => {
                                        s.message = Some(error);
                                        cx.notify();
                                    }
                                    None => (),
                                }
                            });
                    }),
                );
            }
            sub
        })
    }
}
