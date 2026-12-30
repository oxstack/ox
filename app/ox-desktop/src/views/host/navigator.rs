use super::*;
use crate::defined::Group;
use gpui_component::menu::ContextMenuExt;
use std::path::PathBuf;

#[derive(Default)]
pub(super) struct Navigator {
    pub project: Option<Group>,
    pub fleet: bool,
    hunt: ox_desk_core::home_scene::Hunt,
    pub missing_folder: Option<PathBuf>,
    home: Option<(UniformListScrollHandle, String)>,
}

#[derive(Clone)]
pub(super) struct ProjectShortcut {
    pub scope: Group,
    pub name: String,
    pub location: String,
    pub pinned: bool,
    pub waiting: usize,
}

impl Host {
    fn set_navigator_project(
        &mut self,
        project: Option<Group>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_navigator_project(project, true, w, cx);
    }

    fn change_navigator_project(
        &mut self,
        project: Option<Group>,
        focus_list: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.navigator.project == project {
            return;
        }
        self.navigator.project = project;
        self.discovery.thread_ask = None;
        self.navigator.missing_folder = None;
        if self.navigator.project.is_some() {
            self.navigator.home = Some((
                std::mem::take(&mut self.list_scroll),
                self.filter.read(cx).value().to_string(),
            ));
            self.set_navigator_filter("", w, cx);
        } else if let Some((scroll, query)) = self.navigator.home.take() {
            self.list_scroll = scroll;
            self.set_navigator_filter(&query, w, cx);
        }
        self.fleet_tree = Default::default();
        if focus_list {
            self.list_focus.focus(w, cx);
        }
        cx.notify();
    }

    /// Return to this host's Home from a project hub.
    pub(crate) fn show_home(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.set_navigator_project(None, w, cx);
    }

    /// Return to Home without moving focus, for a session opened from the
    /// All hosts overview: the sidebar keeps showing the overview, and the
    /// opened conversation keeps the focus it takes.
    pub(crate) fn leave_project_for_overview(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.change_navigator_project(None, false, w, cx);
    }

    fn set_navigator_filter(&mut self, query: &str, w: &mut Window, cx: &mut Context<Self>) {
        self.filter
            .update(cx, |field, cx| field.set_value(query, w, cx));
        // Switching scope should not show the previous native server search for one debounce cycle.
        self.filter_task = None;
        self.search(query.to_owned(), cx);
    }

    pub(super) fn home_shortcuts(
        &self,
        groups: impl IntoIterator<Item = (Group, (i64, usize))>,
        active: &std::path::Path,
    ) -> Vec<CatalogEntry> {
        let mut groups: std::collections::BTreeMap<_, _> = groups.into_iter().collect();
        let defined = self.discovery.defined.as_ref();
        let current = crate::defined::group(defined, active);
        if let Some(defined) = defined {
            for project in &defined.projects {
                groups
                    .entry(Group::Project(project.id.clone()))
                    .or_default();
            }
        } else {
            groups.entry(current.clone()).or_default();
            for recent in &self.recent.recent {
                groups
                    .entry(Group::Folder(recent.project.clone()))
                    .or_default();
            }
        }
        let mut shortcuts = Vec::new();
        for (scope, (newest, waiting)) in groups {
            let (name, location, pinned_at, order) = match &scope {
                Group::Project(id) => {
                    let Some(project) = defined.and_then(|d| d.find(id)) else {
                        continue;
                    };
                    (
                        project.name.clone(),
                        project.repository.clone().unwrap_or_else(|| {
                            project
                                .folders
                                .first()
                                .map(|path| path.display().to_string())
                                .unwrap_or_default()
                        }),
                        project.pinned_at,
                        self.sidebar.defined_project(id, &project.folders).order,
                    )
                }
                Group::Folder(path) => (
                    ox_desk_core::projects::folder_name(path),
                    path.display().to_string(),
                    self.sidebar
                        .project_starred_at(path)
                        .and_then(|at| at.try_into().ok()),
                    self.sidebar.project_order(path),
                ),
                Group::Recent => continue,
            };
            let pinned = pinned_at.is_some();
            let active = scope == current;
            shortcuts.push((
                ProjectShortcut {
                    scope,
                    name,
                    location,
                    pinned,
                    waiting,
                },
                pinned_at,
                order,
                active,
                newest,
            ));
        }
        shortcuts.sort_by(|a, b| {
            let rank = |name, pinned_at, order, active, newest| crate::defined::Rank {
                name,
                pinned_at,
                order,
                active,
                newest,
            };
            crate::defined::compare(
                &rank(&a.0.name, a.1, a.2, a.3, a.4),
                &rank(&b.0.name, b.1, b.2, b.3, b.4),
            )
            .then_with(|| a.0.scope.cmp(&b.0.scope))
        });
        let mut rows = Vec::new();
        if !shortcuts.is_empty() {
            rows.push(CatalogEntry::NavigatorHeading("Projects"));
            rows.extend(
                shortcuts
                    .into_iter()
                    .map(|(shortcut, ..)| CatalogEntry::ProjectShortcut(shortcut)),
            );
        }
        rows
    }

    pub(super) fn navigator_section(p: Palette, width: Pixels, label: &str) -> Div {
        row()
            .w(width)
            .h(px(crate::kit::ROW_HEIGHT))
            .px(px(crate::kit::GUTTER))
            .gap(px(SPACE_S))
            .child(div().flex_shrink_0().w(px(10.)).h(px(2.)).bg(rgb(p.accent)))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(p.text(Step::Meta))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(p.muted))
                    .child(label.to_uppercase()),
            )
            .child(div().min_w_0().flex_1().h(px(1.)).bg(rgb(p.line)))
    }

    pub(super) fn project_shortcut_row(
        &self,
        project: &ProjectShortcut,
        p: Palette,
        width: Pixels,
        cx: &Context<Self>,
    ) -> AnyElement {
        let scope = project.scope.clone();
        let id = match &scope {
            Group::Project(id) => format!("hub-project-{id}"),
            Group::Folder(path) => format!("hub-folder-{}", path.display()),
            Group::Recent => unreachable!("unassigned activity has no project shortcut"),
        };
        let start_scope = scope.clone();
        let start_id = format!("{id}-new");
        let menu = match &scope {
            Group::Project(id) => self
                .discovery
                .defined
                .as_ref()
                .and_then(|d| d.find(id))
                .map(|p| {
                    self.defined_project_menu(
                        id,
                        &p.folders,
                        project.pinned,
                        self.sidebar.defined_project(id, &p.folders).color,
                        cx,
                    )
                }),
            _ => None,
        };
        let button = crate::kit::nav_row(
            id,
            format!("Open project {}", project.name),
            crate::kit::ROW_HEIGHT - 2.,
            true,
            cx.listener(move |s, _, w, cx| s.set_navigator_project(Some(scope.clone()), w, cx)),
        )
        .border_1()
        .border_color(rgb(p.line))
        .bg(rgb(p.surface()))
        .tooltip(if project.location.is_empty() {
            project.name.clone()
        } else {
            project.location.clone()
        })
        .child(
            row()
                .w_full()
                .gap(px(SPACE_S))
                .child(
                    gpui_component::Icon::new(gpui_component::IconName::Folder)
                        .size(px(16.))
                        .text_color(rgb(p.accent)),
                )
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(p.text(Step::Ui))
                                .line_height(p.text(Step::Ui))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.fg))
                                .child(project.name.clone()),
                        )
                        .when(!project.location.is_empty(), |d| {
                            d.child(
                                div()
                                    .truncate()
                                    .text_size(p.text(Step::Meta))
                                    .line_height(p.text(Step::Meta))
                                    .text_color(rgb(p.muted))
                                    .child(project.location.clone()),
                            )
                        }),
                )
                .when(project.waiting > 0, |r| {
                    r.child(
                        div()
                            .text_size(p.text(Step::Meta))
                            .text_color(rgb(p.warning))
                            .child(format!("{} waiting", project.waiting)),
                    )
                })
                .when(project.pinned, |r| r.child(small(p, "★")))
                .child(
                    gpui_component::Icon::new(gpui_component::IconName::ChevronRight)
                        .size(px(13.))
                        .text_color(rgb(p.muted)),
                ),
        );
        let button = if let Some(menu) = menu {
            button
                .context_menu(move |m, w, cx| menu(m, w, cx))
                .into_any_element()
        } else {
            button.into_any_element()
        };
        div()
            .w(width)
            .h(px(crate::kit::ROW_HEIGHT))
            .flex()
            .items_center()
            .px(px(crate::kit::GUTTER))
            .child(div().min_w_0().flex_1().child(button))
            .child(crate::kit::icon_button(
                p,
                start_id,
                "+",
                format!("New thread in {}", project.name),
                cx.listener(move |s, _, w, cx| {
                    s.set_navigator_project(Some(start_scope.clone()), w, cx);
                    s.start_navigator_thread(w, cx);
                }),
            ))
            .into_any_element()
    }

    fn toggle_scene(&mut self, cx: &mut Context<Self>) {
        let save = crate::app::overview::change(cx, |prefs| prefs.scene = !prefs.scene);
        cx.spawn(async move |this, cx| {
            if let Err(e) = save.await {
                let _ = this.update(cx, |s, cx| {
                    s.message = Some(format!("Could not save the Home scene: {e}"));
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn navigator_header(
        &self,
        p: Palette,
        pane_ready: bool,
        scratch_ready: bool,
        viewport_height: Pixels,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let title = match &self.navigator.project {
            Some(Group::Project(id)) => self
                .discovery
                .defined
                .as_ref()
                .and_then(|d| d.find(id))
                .map_or_else(|| "Project unavailable".to_owned(), |p| p.name.clone()),
            Some(Group::Folder(path)) => ox_desk_core::projects::folder_name(path),
            _ if self.fleet_tree.overview => "All hosts".to_owned(),
            _ => "Home".to_owned(),
        };
        let scoped = self.navigator.project.is_some();
        let overview = self.fleet_tree.overview;
        let workspace = self.workspace.as_ref().and_then(WeakEntity::upgrade);
        let scope_choice = !scoped
            && workspace
                .as_ref()
                .is_some_and(|ws| ws.read(cx).overview_available());
        let host_name = workspace
            .as_ref()
            .and_then(|ws| {
                ws.read(cx)
                    .session_host_name(&self.link.remote().map(|h| h.id.clone()), cx)
            })
            .unwrap_or_else(|| {
                self.link
                    .remote()
                    .map_or_else(|| "This computer".to_owned(), |h| h.name.clone())
            });
        let needs_folder = matches!(&self.navigator.project, Some(Group::Project(_)))
            && self.navigator_folder().is_none()
            || self.navigator.missing_folder.is_some();
        let new_label = if needs_folder {
            "Choose folder"
        } else {
            "New thread"
        };
        let expanded = !scoped
            && cx
                .try_global::<crate::app::overview::Settings>()
                .is_some_and(|s| s.scene);
        col()
            .px(px(crate::kit::GUTTER))
            .pt(px(SPACE_S))
            .gap(px(SPACE_XS))
            .when(scoped, |d| {
                d.child(
                    row()
                        .flex_wrap()
                        .justify_between()
                        .child(crate::kit::toolbar_button(
                            p,
                            "navigator-home",
                            "‹ Home",
                            true,
                            cx.listener(|s, _, w, cx| s.set_navigator_project(None, w, cx)),
                        ))
                        .children(self.navigator_project_settings(p, cx)),
                )
            })
            .child(
                row()
                    .gap(px(SPACE_XS))
                    .flex_wrap()
                    .justify_between()
                    .child(
                        div()
                            .flex_1()
                            .min_w(p.text(Step::Ui) * 4.)
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(p.text(Step::Ui) * 1.25)
                            .child(title.clone()),
                    )
                    .when(!scoped, |r| {
                        r.child(
                            crate::kit::nav_row(
                                "home-pocket-game",
                                "Play Ox Jump",
                                crate::kit::ICON_SIZE,
                                true,
                                cx.listener(|s, _, w, cx| {
                                    s.open_cabinet(
                                        Some(ox_desk_core::pocket_arcade::CartridgeGame::OxJump),
                                        w,
                                        cx,
                                    )
                                }),
                            )
                            .w(px(40.))
                            .px_0()
                            .justify_center()
                            .child(crate::kit::home_scene::mascot(p, self.navigator.hunt)),
                        )
                        .child(crate::kit::toolbar_button(
                            p,
                            "home-scene",
                            if expanded { "Scene −" } else { "Scene +" },
                            true,
                            cx.listener(|s, _, _, cx| s.toggle_scene(cx)),
                        ))
                    })
                    .child(self.navigator_tools(p, cx)),
            )
            .when(expanded, |d| {
                let view = cx.weak_entity();
                d.child(
                    crate::kit::home_scene::postcard(
                        p,
                        self.navigator.hunt,
                        self.scene_fleet(overview, cx),
                        move |zone, _, cx| {
                            let _ = view.update(cx, |s, cx| {
                                if s.navigator.hunt.tap(zone) {
                                    cx.notify();
                                }
                            });
                        },
                    )
                    .h((viewport_height * 0.14).clamp(px(60.), px(120.))),
                )
            })
            .when(scope_choice, |d| {
                d.child(self.scope_control(p, overview, cx))
            })
            .when(overview, |d| {
                let route = self
                    .discovery
                    .defined
                    .as_ref()
                    .and_then(|d| d.new_thread_route.as_ref());
                d.child(
                    row()
                        .w_full()
                        .gap(px(SPACE_XS))
                        .child(
                            small(p, format!("Start on {host_name}"))
                                .flex_1()
                                .min_w_0()
                                .truncate(),
                        )
                        .when_some(route, |r, route| {
                            r.child(
                                small(p, format!("Default · {}", route.runtime.name())).truncate(),
                            )
                        }),
                )
            })
            .child(
                crate::kit::button(
                    p,
                    "new-session",
                    new_label,
                    self.preferences.is_some() || !self.protocol_update.primary_update(),
                    scoped || pane_ready || scratch_ready,
                    cx.listener(|s, _, w, cx| s.start_navigator_thread(w, cx)),
                )
                .w_full()
                .tooltip(if scoped && !needs_folder {
                    format!("New thread in {title}")
                } else if needs_folder {
                    "Choose a folder for this project".to_owned()
                } else if scratch_ready {
                    format!(
                        "New thread on {host_name}, outside a project · {} starts one in the project you are in",
                        crate::keymap::label(ox_desk_core::keys::Command::New)
                    )
                } else {
                    format!("New thread on {host_name}")
                }),
            )
            .children(self.launch_actions(p, cx))
    }

    /// What the threads listed under the scene are doing: this host's, or every host's in the
    /// overview.
    fn scene_fleet(&self, overview: bool, cx: &App) -> ox_desk_core::home_scene::Fleet {
        if !overview {
            return self.discovery.fleet();
        }
        self.workspace
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .map(|ws| ws.read(cx).scene_fleet(cx))
            .unwrap_or_default()
    }

    /// This host's Home or the All hosts overview, for this device.
    fn scope_control(&self, p: Palette, overview: bool, cx: &Context<Self>) -> Div {
        let choice = |id: &'static str, label: &'static str, all_hosts: bool| {
            crate::kit::choice_button(
                p,
                id,
                label,
                overview == all_hosts,
                true,
                cx.listener(move |s, _, _, cx| {
                    if let Some(ws) = s.workspace.as_ref().and_then(WeakEntity::upgrade) {
                        ws.update(cx, |ws, cx| ws.set_overview_scope(all_hosts, cx));
                    }
                }),
            )
            .flex_1()
        };
        row()
            .w_full()
            .gap(px(SPACE_XS))
            .child(choice("sidebar-scope-host", "This host", false))
            .child(choice("sidebar-scope-all", "All hosts", true))
    }

    pub(super) fn navigator_folder(&self) -> Option<PathBuf> {
        match self.navigator.project.as_ref()? {
            Group::Project(id) => self
                .discovery
                .defined
                .as_ref()?
                .find(id)?
                .folders
                .first()
                .cloned(),
            Group::Folder(folder) => Some(folder.clone()),
            Group::Recent => None,
        }
    }

    pub(super) fn navigator_owns_folder(&self, folder: &std::path::Path) -> bool {
        self.navigator
            .project
            .as_ref()
            .is_some_and(|scope| match scope {
                Group::Project(id) => self
                    .discovery
                    .defined
                    .as_ref()
                    .and_then(|defined| defined.find(id))
                    .is_some_and(|project| project.folders.iter().any(|path| path == folder)),
                Group::Folder(path) => path == folder,
                Group::Recent => false,
            })
    }

    pub(super) fn start_navigator_thread(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(folder) = self.navigator_folder()
            && self.navigator.missing_folder.as_ref() != Some(&folder)
        {
            self.start_scoped_thread(folder, None, w, cx);
        } else if let Some(Group::Project(id)) = &self.navigator.project {
            let project = self
                .discovery
                .defined
                .as_ref()
                .and_then(|d| d.find(id))
                .cloned();
            self.open_project_editor(project, Vec::new(), cx);
            self.navigator.missing_folder = None;
        } else if self.navigator.project.is_some() {
            self.navigator.missing_folder = None;
            self.pick_project(w, cx);
        } else if self.discovery.defined.as_ref().is_some_and(|d| d.scratch) {
            self.new_thread(w, cx);
        } else {
            self.request_active_draft(w, cx);
        }
    }

    fn navigator_project_settings(&self, p: Palette, cx: &Context<Self>) -> Option<AnyElement> {
        let Group::Project(id) = self.navigator.project.as_ref()? else {
            return None;
        };
        let project = self.discovery.defined.as_ref()?.find(id)?.clone();
        let id = project.id.clone();
        let host = cx.weak_entity();
        let meta = self.sidebar.defined_project(&id, &project.folders);
        let actions = self.defined_project_menu(
            &id,
            &project.folders,
            project.pinned_at.is_some(),
            meta.color,
            cx,
        );
        let settings = crate::kit::toolbar_button(
            p,
            "project-settings",
            "Project settings",
            true,
            |_, _, _| {},
        )
        .dropdown_menu(move |menu, w, cx| {
            let mut menu = actions(menu, w, cx).separator();
            for folder in &project.folders {
                let (h, pid, folder) = (host.clone(), id.clone(), folder.clone());
                menu = menu.item(
                    crate::kit::menu_item(format!("New thread in {}", folder.display())).on_click(
                        move |_, w, cx| {
                            let _ = h.update(cx, |s, cx| {
                                if s.discovery
                                    .defined
                                    .as_ref()
                                    .and_then(|d| d.find(&pid))
                                    .is_some_and(|p| p.folders.contains(&folder))
                                {
                                    s.start_scoped_thread(folder.clone(), None, w, cx);
                                }
                            });
                        },
                    ),
                );
            }
            menu
        });
        Some(settings.into_any_element())
    }

    fn navigator_tools(&self, p: Palette, cx: &Context<Self>) -> impl IntoElement + use<> {
        let host = cx.weak_entity();
        gpui_component::popover::Popover::new("navigator-tools")
            .trigger(crate::kit::icon(
                p,
                "navigator-tools-button",
                gpui_component::IconName::Ellipsis,
                "Project & session tools",
                true,
                |_, _, _| {},
            ))
            .content(move |_, _, cx| {
                host.update(cx, |s, cx| s.checkout_controls(p, cx))
                    .unwrap_or_else(|_| div().into_any_element())
            })
    }

    pub(super) fn navigator_footer(
        &self,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let workspace = self.workspace.clone();
        let fleet = self.navigator.fleet;
        row()
            .px(px(crate::kit::GUTTER))
            .gap(px(SPACE_XS))
            .flex_wrap()
            .when_some(workspace, |row, workspace| {
                row.child(crate::kit::toolbar_button(
                    p,
                    "browse-all-sessions",
                    "Browse all sessions",
                    true,
                    move |_, w, cx| {
                        let _ = workspace.update(cx, |s, cx| s.browse_from_navigator(false, w, cx));
                    },
                ))
            })
            .when(
                // The overview already lists every host; a host tree beside it
                // would list them twice.
                self.workspace.is_some()
                    && self.navigator.project.is_none()
                    && !self.fleet_tree.overview
                    // With this computer alone the tree has nothing to add.
                    && (fleet
                        || cx
                            .try_global::<crate::preferences::HostDirectory>()
                            .is_some_and(|hosts| !hosts.0.is_empty())),
                |row| {
                    row.child(crate::kit::toolbar_button(
                        p,
                        "show-fleet-tree",
                        if fleet { "Hide hosts" } else { "Host tree" },
                        true,
                        cx.listener(|s, _, _, cx| {
                            s.navigator.fleet = !s.navigator.fleet;
                            s.fleet_tree = Default::default();
                            s.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
                            cx.notify();
                        }),
                    ))
                },
            )
    }
}
