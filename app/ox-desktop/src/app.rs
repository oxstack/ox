//! Release the session tree if a desktop view fails while building a frame.
pub(crate) mod fleet;
pub(crate) mod ide;
mod navigation;
pub(crate) mod notifications;
pub(crate) mod overview;
pub(crate) mod projects;
use crate::{appearance::Palette, kit, views::host::Host};
use gpui::*;
use std::{
    cell::Cell,
    panic::{self, AssertUnwindSafe},
};

struct FailedView;
impl Global for FailedView {}

thread_local! {
    // View payloads can include model output, local paths, or text from an editor.
    static IN_VIEW: Cell<bool> = const { Cell::new(false) };
}

pub fn install_panic_hook() {
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if IN_VIEW.get() {
            if let Some(loc) = info.location() {
                eprintln!("OX Desktop view failed at {}:{}.", loc.file(), loc.line());
            } else {
                eprintln!("OX Desktop view failed.");
            }
        } else {
            previous(info);
        }
    }));
}

pub fn guard<T: 'static>(
    cx: &mut Context<T>,
    draw: impl FnOnce(&mut Context<T>) -> AnyElement,
) -> AnyElement {
    try_draw(cx, draw).unwrap_or_else(|| div().into_any_element())
}

pub fn try_draw<T: 'static, R>(
    cx: &mut Context<T>,
    draw: impl FnOnce(&mut Context<T>) -> R,
) -> Option<R> {
    if cx.has_global::<FailedView>() {
        return None;
    }
    let nested = IN_VIEW.replace(true);
    let result = panic::catch_unwind(AssertUnwindSafe(|| draw(cx)));
    IN_VIEW.set(nested);
    match result {
        Ok(output) => Some(output),
        Err(_) => {
            cx.set_global(FailedView);
            None
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ClientOnly(pub bool);
impl Global for ClientOnly {}

struct MainWorkspace(WeakEntity<Workspace>, AnyWindowHandle);
impl Global for MainWorkspace {}

/// Bring the main window forward and act on its workspace. Returns whether there is one.
pub(crate) fn in_main_window(
    cx: &mut App,
    act: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> bool {
    let Some((workspace, window)) = cx
        .try_global::<MainWorkspace>()
        .and_then(|main| Some((main.0.upgrade()?, main.1)))
    else {
        return false;
    };
    // A menu can run this while the window is already being updated.
    cx.defer(move |cx| {
        let _ = window.update(cx, |_, window, cx| {
            window.activate_window();
            workspace.update(cx, |workspace, cx| act(workspace, window, cx));
        });
    });
    true
}

type OpenTerminal =
    Box<dyn FnOnce(&mut Window, &mut Context<Workspace>) -> Entity<crate::terminal::Workspace>>;

pub(crate) fn queue_terminal(
    cx: &mut App,
    open: impl FnOnce(&mut Window, &mut Context<Workspace>) -> Entity<crate::terminal::Workspace>
    + 'static,
) -> bool {
    let Some(workspace) = cx
        .try_global::<MainWorkspace>()
        .and_then(|main| main.0.upgrade())
    else {
        return false;
    };
    cx.defer(move |cx| {
        workspace.update(cx, |s, cx| {
            s.open_terminal = Some(Box::new(open));
            cx.notify();
        })
    });
    true
}

pub struct Workspace {
    terminal: Option<Entity<crate::terminal::Workspace>>,
    open_terminal: Option<OpenTerminal>,
    terminal_return: Option<FocusHandle>,
    local: Option<Entity<Host>>,
    hosts: std::collections::HashMap<String, Entity<Host>>,
    active: Option<String>,
    settings: Option<Entity<crate::preferences::Hosts>>,
    error: Option<String>,
    inventory: std::collections::HashMap<Option<String>, Entity<fleet::Inventory>>,
    page: Option<fleet::Page>,
    chooser: Option<projects::Chooser>,
    pending_worktree_start: Option<projects::PendingWorkspaceWorktree>,
    project_request: u64,
    tree: fleet::tree::Expansion,
    pub(crate) tree_cursor: Option<String>,
    pub(crate) tree_focus: FocusHandle,
    tree_scroll: UniformListScrollHandle,
    /// The sidebar's All hosts overview: the leads whose workers are expanded,
    /// its scroll position and its filter. They belong to the workspace, so the
    /// overview stays put when a row opens a session on another host.
    pub(crate) overview_open: std::collections::HashSet<fleet::Destination>,
    /// A minute clock rebuilds the overview while it is shown.
    overview_clock: bool,
    /// The window has focus, so the overview's history may refresh.
    window_active: bool,
    pub(crate) overview_scroll: UniformListScrollHandle,
    pub(crate) overview_filter: Entity<gpui_component::input::InputState>,
    navigation_revision: u64,
    fleet_page_cache: std::cell::RefCell<Option<fleet::PageCache>>,
    scoped_search: bool,
    searching: bool,
    search_return: Option<FocusHandle>,
    /// Where the keyboard was before Hosts, Inbox, Projects or All sessions opened.
    page_return: Option<FocusHandle>,
    /// A Hosts page closed with a form still to finish.
    parked_hosts: Option<Entity<crate::preferences::Hosts>>,
    /// The row Enter opens on Inbox, All sessions and the search over every host.
    page_row: Option<usize>,
    page_scroll: UniformListScrollHandle,
    filter: Entity<gpui_component::input::InputState>,
    _failure: Subscription,
    _updates: Subscription,
    _directory: Subscription,
    _overview: Subscription,
}
impl Workspace {
    pub fn new(
        local: Option<Entity<Host>>,
        restore_host: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        if !cx.has_global::<projects::Recent>() {
            cx.set_global(projects::Recent(
                crate::workspace_state::read_preference("project-hosts.json").unwrap_or_default(),
            ));
        }
        let owner = cx.weak_entity();
        cx.set_global(MainWorkspace(owner, w.window_handle()));
        notifications::listen(w, cx);
        cx.observe_window_activation(w, |s, w, cx| {
            s.window_active = w.is_window_active();
            if s.window_active {
                crate::appearance::follow_system_motion(cx);
            }
            // Returning to the window refreshes the overview's saved
            // history, as the Sessions and Inbox pages do when shown.
            if s.window_active && s.overview_shown(cx) {
                s.refresh_overview_history(fleet::tree::overview::ON_RETURN, cx);
            }
            cx.notify()
        })
        .detach();
        let failure = cx.observe_global::<FailedView>(|s, cx| {
            s.local.take();
            s.hosts.clear();
            s.inventory.clear();
            cx.notify();
        });
        let settings = (local.is_none()
            && cx
                .global::<crate::preferences::HostDirectory>()
                .0
                .is_empty())
        .then(|| cx.new(|cx| crate::preferences::Hosts::new(w, cx)));
        if let Some(hosts) = &settings {
            Self::watch_host_order(hosts, w, cx);
        }
        let filter = kit::field(
            "",
            "Filter by title, project, @host or is:waiting",
            false,
            w,
            cx,
        );
        cx.subscribe_in(
            &filter,
            w,
            |s, _, event: &gpui_component::input::InputEvent, w, cx| {
                if matches!(event, gpui_component::input::InputEvent::PressEnter { .. }) {
                    s.open_page_row(w, cx);
                } else if matches!(event, gpui_component::input::InputEvent::Change) {
                    s.page_row = None;
                    s.page_scroll.scroll_to_item(0, ScrollStrategy::Top);
                }
                cx.notify();
            },
        )
        .detach();
        let overview_filter = kit::field("", "Search all hosts", false, w, cx);
        cx.subscribe_in(
            &overview_filter,
            w,
            |s, _, event: &gpui_component::input::InputEvent, w, cx| {
                // Focus and blur leave the rows as they are.
                match event {
                    gpui_component::input::InputEvent::PressEnter { .. } => {
                        s.open_first_overview_row(w, cx)
                    }
                    gpui_component::input::InputEvent::Change => s.fleet_changed(cx),
                    _ => {}
                }
            },
        )
        .detach();
        let owner = cx.weak_entity();
        let window_id = w.window_handle().window_id();
        let bindings = crate::keymap::bindings(cx);
        cx.intercept_keystrokes(move |event, w, cx| {
            if w.window_handle().window_id() != window_id || w.default_prevented() {
                return;
            }
            let key = &event.keystroke;
            if key.key == "escape"
                && owner
                    .read_with(cx, |s, _| s.pending_worktree_start.is_some())
                    .unwrap_or(false)
            {
                let _ = owner.update(cx, |s, cx| {
                    s.pending_worktree_start = None;
                    cx.notify();
                });
                w.prevent_default();
                cx.stop_propagation();
                return;
            }
            if key.key == "escape"
                && let Some(host) = owner
                    .read_with(cx, |s, _| s.covered_host().cloned())
                    .ok()
                    .flatten()
            {
                host.update(cx, |host, cx| host.escape_pressed(cx));
            }
            if owner
                .read_with(cx, |s, _| s.chooser.is_some())
                .unwrap_or(false)
            {
                if key.modifiers == Modifiers::default() || key.modifiers == Modifiers::shift() {
                    let _ = owner.update(cx, |s, cx| {
                        s.chooser_key(&key.key, key.modifiers.shift, w, cx)
                    });
                }
                return;
            }
            let command = bindings
                .iter()
                .find(|(binding, _)| binding.key == key.key && binding.modifiers == key.modifiers)
                .map(|(_, command)| *command);
            let plain = (key.modifiers == Modifiers::default()).then_some(key.key.as_str());
            let used = owner
                .update(cx, |s, cx| s.page_key(command, plain, w, cx))
                .unwrap_or(false);
            if used {
                w.prevent_default();
                cx.stop_propagation();
            }
        })
        .detach();
        let mut workspace = Self {
            terminal: None,
            open_terminal: None,
            terminal_return: None,
            inventory: Default::default(),
            chooser: None,
            pending_worktree_start: None,
            project_request: 0,
            tree: Default::default(),
            tree_cursor: None,
            tree_focus: cx.focus_handle(),
            tree_scroll: Default::default(),
            overview_open: Default::default(),
            overview_clock: false,
            window_active: w.is_window_active(),
            overview_scroll: Default::default(),
            overview_filter,
            navigation_revision: 0,
            fleet_page_cache: std::cell::RefCell::new(None),
            scoped_search: false,
            searching: false,
            search_return: None,
            page_return: None,
            parked_hosts: None,
            page_row: None,
            page_scroll: Default::default(),
            page: None,
            filter,
            local,
            hosts: Default::default(),
            active: None,
            settings,
            error: None,
            _failure: failure,
            _updates: cx.observe_global::<crate::updates::Updates>(|_, cx| cx.notify()),
            _overview: cx.observe_global::<overview::Settings>(|s, cx| s.fleet_changed(cx)),
            _directory: cx.observe_global::<crate::preferences::HostDirectory>(|s, cx| {
                let saved = &cx.global::<crate::preferences::HostDirectory>().0;
                s.hosts.retain(|id, view| {
                    saved
                        .iter()
                        .any(|h| &h.id == id && view.read(cx).paired_with(h))
                });
                if s.active
                    .as_ref()
                    .is_some_and(|id| !s.hosts.contains_key(id))
                {
                    s.active = None;
                }
                s.sync_inventory(cx);
                cx.notify();
            }),
        };
        if let Some(host) = &workspace.local {
            workspace.attach_host(host, w, cx);
        }
        workspace.sync_inventory(cx);
        if restore_host
            && let Ok(Some(id)) =
                crate::workspace_state::read_preference::<Option<String>>("selected-host.json")
            && let Some(host) = cx
                .global::<crate::preferences::HostDirectory>()
                .0
                .iter()
                .find(|host| host.id == id)
                .cloned()
        {
            workspace.select(host, w, cx);
        }
        workspace
    }
    fn attach_host(&self, view: &Entity<Host>, w: &mut Window, cx: &mut Context<Self>) {
        let workspace = cx.entity();
        view.update(cx, |host, cx| {
            host.workspace = Some(workspace.downgrade());
            cx.observe(&workspace, |host, workspace, cx| {
                if workspace.read(cx).visible_host().map(Entity::entity_id) != Some(cx.entity_id())
                {
                    host.hide_palette(cx);
                }
            })
            .detach();
        });
        cx.subscribe(view, |s, _, request: &fleet::EnsureInventory, cx| {
            s.ensure_library(Some(&fleet::Query::parse(&request.query)), cx);
        })
        .detach();
        cx.subscribe_in(
            view,
            w,
            |s, host, request: &projects::NewProjectSession, w, cx| {
                if s.visible_host() == Some(host) {
                    s.pick_for_workbench(request, w, cx);
                }
            },
        )
        .detach();
        cx.subscribe(view, |s, host, used: &projects::UsedProject, cx| {
            if s.visible_host() == Some(&host) {
                s.remember_project(&used.0, cx);
            }
        })
        .detach();
        cx.subscribe_in(view, w, |s, _, target: &fleet::Destination, w, cx| {
            s.open_destination(target, w, cx)
        })
        .detach();
    }
    pub(crate) fn visible_host(&self) -> Option<&Entity<Host>> {
        if self.terminal.is_some()
            || self.chooser.is_some()
            || self.searching
            || self.settings.is_some()
            || self.page.is_some()
        {
            return None;
        }
        match &self.active {
            Some(id) => self.hosts.get(id),
            None => self.local.as_ref(),
        }
    }
    pub(crate) fn session_host_name(&self, id: &Option<String>, cx: &App) -> Option<String> {
        (self.inventory.contains_key(id) && self.inventory.keys().any(Option::is_some))
            .then(|| self.host_name(id, cx))
    }
    pub(crate) fn navigation_revision(&self) -> u64 {
        self.navigation_revision
    }
    fn fleet_changed(&mut self, cx: &mut Context<Self>) {
        self.navigation_revision = self.navigation_revision.wrapping_add(1);
        if let Some(view) = self.visible_host() {
            gpui::App::notify(cx, view.entity_id());
        }
        cx.notify();
    }
    pub(crate) fn send_local_error_report(
        &mut self,
        report: ox_desk_core::error_report::ErrorReport,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(local) = self.local.clone() else {
            return false;
        };
        self.set_active(None);
        local.update(cx, |host, cx| host.send_error_report(report, window, cx));
        cx.notify();
        true
    }

    /// Return from the terminal view to what it covered.
    fn close_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(terminal) = self.terminal.take() else {
            return;
        };
        terminal.update(cx, |terminal, cx| terminal.remember_layout(cx));
        if let Some(focus) = self.terminal_return.take() {
            window.on_next_frame(move |w, cx| focus.focus(w, cx));
        }
        cx.notify();
    }

    /// The host view the workbench shows once the Hosts page and the fleet
    /// pages are closed: the active host, or this computer.
    fn workbench_host(&self) -> Option<&Entity<Host>> {
        match &self.active {
            Some(id) => self.hosts.get(id),
            None => self.local.as_ref(),
        }
    }

    /// The workbench host while a page, a chooser or a terminal covers it.
    fn covered_host(&self) -> Option<&Entity<Host>> {
        self.workbench_host()
            .filter(|_| self.visible_host().is_none())
    }

    /// The Hosts page's link to the host order closes that page and opens
    /// the order in the workbench host's Settings. Without a workbench host,
    /// as on a client-only desktop before a host is chosen, the page does not
    /// offer the link.
    fn watch_host_order(
        hosts: &Entity<crate::preferences::Hosts>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = cx.weak_entity();
        hosts.update(cx, |hosts, _| {
            hosts.offer_order_link(std::rc::Rc::new(move |cx: &App| {
                workspace
                    .upgrade()
                    .is_some_and(|ws| ws.read(cx).workbench_host().is_some())
            }))
        });
        cx.subscribe_in(
            hosts,
            w,
            |s, _, _: &crate::preferences::ShowHostOrder, w, cx| {
                let Some(view) = s.workbench_host().cloned() else {
                    return;
                };
                s.show_workbench(cx);
                s.chooser = None;
                s.searching = false;
                s.search_return = None;
                view.update(cx, |view, cx| view.show_host_order(w, cx));
                cx.notify();
            },
        )
        .detach();
    }

    fn set_active(&mut self, id: Option<String>) {
        self.chooser = None;
        self.searching = false;
        self.search_return = None;
        if self.active != id {
            self.tree_cursor = None;
            crate::workspace_state::remember_host(id.clone());
            if let Some(entry) = self.inventory.get(&id) {
                self.tree.activate(entry.entity_id());
            }
            self.navigation_revision = self.navigation_revision.wrapping_add(1);
            self.active = id;
        }
    }

    fn select(
        &mut self,
        host: crate::platform::hosts::SavedHost,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chooser = None;
        self.searching = false;
        self.search_return = None;
        self.show_workbench(cx);
        self.error = None;
        if self.hosts.contains_key(&host.id) {
            self.set_active(Some(host.id));
            cx.notify();
            return;
        }
        let link = crate::platform::HostLink::Remote(host.clone());
        let recent =
            crate::workspace_state::read_preference::<crate::workspace_state::LastWorkspace>(
                &link.state_file("workspace.json"),
            )
            .unwrap_or_default();
        if let Some(route) = recent.saved_route(&recent.project)
            && recent.project.is_absolute()
        {
            self.show_project(host, recent.project, route, w, cx);
            return;
        }
        let owner = cx.weak_entity();
        let handle = w.window_handle();
        self.error = crate::views::remote_project::open(
            host.clone(),
            None,
            move |path, route, cx| {
                let _ = handle.update(cx, |_, w, cx| {
                    owner.update(cx, |s, cx| s.show_project(host, path, route, w, cx))
                });
            },
            cx,
        )
        .err();
        cx.notify();
    }

    fn show_project(
        &mut self,
        host: crate::platform::hosts::SavedHost,
        path: std::path::PathBuf,
        route: ox_desk_core::store::Route,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !cx
            .global::<crate::preferences::HostDirectory>()
            .0
            .iter()
            .any(|h| h.same_pairing(&host))
        {
            return;
        }
        let id = host.id.clone();
        let link = crate::platform::HostLink::Remote(host);
        let layouts = crate::workspace_state::read_preference(&link.state_file("layout.json"))
            .unwrap_or_default();
        let view = cx.new(|cx| Host::new(link, Some(route), path, layouts, None, false, w, cx));
        self.attach_host(&view, w, cx);
        self.hosts.insert(id.clone(), view);
        self.set_active(Some(id));
        self.show_workbench(cx);
        cx.notify();
    }
}
impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::platform::restore_probe::first_frame(window);
        crate::platform::layout_probe::begin_frame(window, "OX Desktop", || ());
        if let Some(open) = self.open_terminal.take() {
            if self.terminal.is_none() {
                self.terminal_return = window.focused(cx);
            }
            self.terminal = Some(open(window, cx));
        }
        if let Some(terminal) = self.terminal.clone() {
            let palette = Palette::get(cx);
            let back = kit::button(
                palette,
                "terminal-back",
                "Back to workbench",
                false,
                true,
                cx.listener(|workspace, _, w, cx| workspace.close_terminal(w, cx)),
            )
            .into_any_element();
            return kit::col()
                .size_full()
                .child(crate::chrome::secondary_titlebar(
                    palette,
                    "integrated-terminal-titlebar",
                    terminal.read(cx).context_title(),
                    Some(back),
                    window,
                    cx,
                ))
                .child(div().flex_1().min_h_0().child(terminal))
                .into_any_element();
        }
        if !cx.has_global::<FailedView>() {
            let p = Palette::get(cx);
            let active = self
                .active
                .as_ref()
                .and_then(|id| self.hosts.get(id))
                .or(self.local.as_ref());
            let bar = self.host_strip(p, window, cx);
            let mut view = kit::col()
                .relative()
                .size_full()
                .bg(rgb(p.bg))
                .text_color(rgb(p.fg))
                .child(bar);
            if self.settings.is_some() || self.page.is_some() {
                view = view.child(self.fleet_navigation(p, cx));
            }
            if let Some(banner) = crate::updates::banner(p, cx) {
                view = view.child(banner);
            }
            if let Some(error) = &self.error {
                view = view.child(kit::banner_tone_dismiss(
                    p,
                    "workspace-error",
                    "workspace-error-dismiss",
                    p.error,
                    error.clone(),
                    cx.listener(|s, _, _, cx| {
                        s.error = None;
                        cx.notify();
                    }),
                ));
            }
            let showing_fleet = self.chooser.is_none()
                && (self.searching
                    || (self.settings.is_none()
                        && matches!(self.page, Some(fleet::Page::Sessions | fleet::Page::Inbox))));
            if !showing_fleet {
                self.fleet_page_cache.borrow_mut().take();
            }
            if self.chooser.is_some() {
                view = view.child(self.project_chooser(cx));
            } else if self.searching {
                view = view.child(self.fleet_view(fleet::Page::Sessions, cx));
            } else if let Some(settings) = &self.settings {
                view = view.child(
                    div()
                        .id("manage-hosts-pane")
                        .overflow_y_scroll()
                        .flex_1()
                        .min_h_0()
                        .child(kit::page_column().child(settings.clone())),
                );
            } else if self.page == Some(fleet::Page::Projects) {
                view = view.child(self.projects_page(cx));
            } else if let Some(page) = self.page {
                view = view.child(self.fleet_view(page, cx));
            } else if let Some(host) = active {
                view = view.child(div().relative().flex_1().min_h_0().child(host.clone()));
            } else {
                let (rows, _) = self.tree_rows(&None, "", None, cx);
                let ws = cx.weak_entity();
                let keyboard = fleet::tree::Keyboard::new(
                    &rows,
                    self.tree_scroll.clone(),
                    self.tree_focus.clone(),
                    None,
                );
                keyboard.recover(self.tree_cursor.as_deref(), ws.clone(), None, window);
                let width = px(300.).min(window.viewport_size().width);
                view = view.child(
                    kit::col()
                        .w(width)
                        .flex_1()
                        .min_h_0()
                        .bg(rgb(p.nav))
                        .child(kit::small(p, "Choose a host to open a project."))
                        .child(
                            uniform_list(
                                "client-hosts",
                                rows.len(),
                                cx.processor(move |s, range: std::ops::Range<usize>, _, _| {
                                    range
                                        .map(|i| {
                                            rows[i].render(
                                                &ws,
                                                width,
                                                p,
                                                &keyboard,
                                                i,
                                                s.tree_cursor.as_deref(),
                                            )
                                        })
                                        .collect::<Vec<_>>()
                                }),
                            )
                            .track_scroll(&self.tree_scroll)
                            .flex_1()
                            .min_h_0(),
                        ),
                );
            }
            if let Some(overlay) = self.workspace_worktree_hook_overlay(window, cx) {
                view = view.child(overlay);
            }
            return view.into_any_element();
        }
        let p = Palette::get(cx);
        kit::col()
            .size_full()
            .bg(rgb(p.bg))
            .text_color(rgb(p.fg))
            .child(crate::chrome::secondary_titlebar(
                p,
                "failed-workspace-titlebar",
                "OX Desktop",
                None,
                window,
                cx,
            ))
            .child(
                kit::col()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child("OX Desktop closed the workspace after a display error.")
                    .child(kit::small(
                        p,
                        "Reopen the app to resume a saved conversation.",
                    ))
                    .child(kit::button(
                        p,
                        "close-failed-workspace",
                        "Close window",
                        true,
                        true,
                        |_, window, _| window.remove_window(),
                    )),
            )
            .into_any_element()
    }
}
