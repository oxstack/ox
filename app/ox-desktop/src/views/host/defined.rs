//! Defined projects in the sidebar: pinning and editing from a group header or a thread,
//! and taking the host's answer.
use super::*;
use ox_desk_core::host_protocol::{Project, ProjectEdit};
use std::path::Path;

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
        self.start_thread(project, chosen, None, w, cx);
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
            w,
            cx,
        );
    }

    fn start_thread(
        &mut self,
        project: Option<PathBuf>,
        chosen: Option<Route>,
        report: Option<ox_desk_core::error_report::ErrorReport>,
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
            self.request_project_draft(project, route, w, cx);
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
        thread_default: bool,
        has_default: bool,
        mut menu: gpui_component::menu::PopupMenu,
        window: &mut Window,
        cx: &mut Context<gpui_component::menu::PopupMenu>,
    ) -> gpui_component::menu::PopupMenu {
        for (route, default) in &routes {
            let (h, r) = (host.clone(), route.clone());
            let label = if *default {
                format!("{} · default", route.label())
            } else {
                route.label()
            };
            menu = menu.item(crate::kit::menu_item(label).on_click(move |_, w, cx| {
                let _ = h.update(cx, |s, cx| {
                    if let Some(ask) = s.discovery.thread_ask.take() {
                        s.start_thread(ask.project, Some(r.clone()), ask.report, w, cx);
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
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        use gpui_component::menu::DropdownMenu as _;
        let defined = self.discovery.defined.as_ref()?;
        let routes = crate::defined::thread_routes(defined);
        let (thread_default, has_default) =
            (defined.thread_default, defined.new_thread_route.is_some());
        let host = cx.weak_entity();
        Some(
            crate::kit::toolbar_button(p, id, label, !routes.is_empty(), |_, _, _| {})
                .dropdown_menu(move |menu, window, cx| {
                    Self::thread_route_menu(
                        host.clone(),
                        routes.clone(),
                        thread_default,
                        has_default,
                        menu,
                        window,
                        cx,
                    )
                })
                .into_any_element(),
        )
    }

    /// New thread and New project under New session, on a host that defines projects.
    pub(super) fn defined_actions(
        &self,
        p: Palette,
        gutter: Pixels,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let defined = self.discovery.defined.as_ref()?;
        let mut line = row().gap(px(SPACE_XS)).pt(px(SPACE_XS)).px(gutter);
        // New session above already starts a draft on the default agent route, so
        // a second "New thread" row here would be duplicate chrome. The route
        // picker on the draft switches harness before the first message.
        line = line.child(crate::kit::toolbar_button(
            p,
            "new-defined-project",
            "New project",
            true,
            cx.listener(|s, _, _, cx| s.open_project_editor(None, Vec::new(), cx)),
        ));
        // New thread found no usable route: say why and let the person choose.
        let line = match &self.discovery.thread_ask {
            Some(ask) => col()
                .child(line)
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
                        .children(self.new_thread_with(p, "ask-thread-route", "Choose route…", cx))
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
            None => col().child(line),
        };
        // Until the host can read its projects file, every session shows as outside a
        // project; say why, and offer the repair here too: without paired hosts this
        // window has no Projects page.
        let Some(notice) = crate::defined::notice(defined, &self.discovery.repair) else {
            return Some(line.into_any_element());
        };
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
                        cx.listener(|s, _, _, cx| {
                            s.discovery.repair.dismiss();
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

    /// Defined project groups as rendered, for Move up and Move down.
    pub(super) fn ordered_defined(&self) -> Vec<(String, Vec<PathBuf>)> {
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
