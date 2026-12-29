//! The host strip stays in the same place as the workbench changes underneath it.
use super::{Workspace, fleet::Page};
use crate::{appearance::Palette, chrome, kit};
use gpui::{prelude::*, *};
use gpui_component::{IconName, WindowExt as _};
use ox_desk_core::keys::Command;

impl Workspace {
    /// Take the Hosts page away. One with a form still to finish is kept, and
    /// opening Hosts again continues it.
    pub(super) fn close_hosts(&mut self, cx: &mut Context<Self>) {
        if let Some(hosts) = self.settings.take()
            && hosts.read(cx).holds_draft(cx)
        {
            self.parked_hosts = Some(hosts);
        }
    }

    /// Hosts, Inbox, Projects or All sessions covers the workbench.
    fn page_open(&self) -> bool {
        self.settings.is_some() || self.page.is_some()
    }

    /// Whether there is something to go back to under an open page. A client-only
    /// desktop has nothing before its first host.
    fn can_leave_page(&self, cx: &App) -> bool {
        self.page_open()
            && (self.workbench_host().is_some()
                || !cx
                    .global::<crate::preferences::HostDirectory>()
                    .0
                    .is_empty())
    }

    /// Remember where the keyboard was before a page covers the workbench, and
    /// take it from the field that is about to be hidden: a composer nobody
    /// sees would keep Escape for itself.
    fn cover_workbench(&mut self, window: &mut Window, cx: &mut App) {
        if !self.page_open() {
            self.page_return = window.focused(cx);
        }
        window.blur(cx);
    }

    /// Show the workbench in place of an open page, to go to a session on it. The
    /// keyboard does not return to the one the page was opened from.
    pub(super) fn show_workbench(&mut self, cx: &mut Context<Self>) {
        self.close_hosts(cx);
        self.page = None;
        self.page_return = None;
    }

    /// Close the open page and return to the session under it, with the keyboard
    /// where it was.
    pub(super) fn leave_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.page_return.take();
        self.show_workbench(cx);
        if let Some(focus) = focus {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    /// Keys on a page over the workbench. Returns whether the key was used.
    pub(super) fn page_key(
        &mut self,
        command: Option<Command>,
        plain: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.terminal.is_some() || self.visible_host().is_some() {
            return false;
        }
        if command == Some(Command::Palette) || (plain == Some("escape") && self.searching) {
            return self.toggle_search(window, cx);
        }
        let listed = self.searching
            || (self.settings.is_none() && matches!(self.page, Some(Page::Sessions | Page::Inbox)));
        match (command, plain) {
            (Some(command @ (Command::New | Command::Settings | Command::Shortcuts)), _)
                if self.workbench_host().is_some() =>
            {
                self.run_command(command, window, cx);
                true
            }
            (None, Some("escape")) => self.page_escape(window, cx),
            // A focused control or field handles Enter itself.
            (None, Some("enter")) if listed && window.focused(cx).is_none() => {
                self.open_page_row(window, cx)
            }
            // While an input method composes in the filter, the arrows choose its
            // candidates.
            (None, Some(key @ ("up" | "down"))) if listed && !self.composing(window, cx) => {
                self.step_page_row(key == "down", cx);
                true
            }
            _ => false,
        }
    }

    /// An input method holds unfinished text in the filter.
    fn composing(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.filter
            .update(cx, |f, cx| f.marked_text_range(window, cx).is_some())
    }

    /// Open the highlighted session of the listed page.
    pub(super) fn open_page_row(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(target) = self.page_target(self.listed_page(), cx) else {
            return false;
        };
        self.open_destination(&target, window, cx);
        true
    }

    /// The search over every host, from the palette shortcut on a page.
    fn toggle_search(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.searching {
            if self.composing(window, cx) {
                return false;
            }
            self.searching = false;
            if let Some(focus) = self.search_return.take() {
                focus.focus(window, cx);
            }
        } else {
            self.search_return = window.focused(cx);
            self.searching = true;
            self.page_row = None;
            self.ensure_library(None, cx);
            let field = self.filter.clone();
            window.on_next_frame(move |w, cx| field.read(cx).focus_handle(cx).focus(w, cx));
        }
        cx.notify();
        true
    }

    /// Escape clears the page's filter first, then returns to the session. It stays
    /// with a text field or a menu that has the keyboard.
    fn page_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.can_leave_page(cx) {
            return false;
        }
        if self.filter.read(cx).focus_handle(cx).is_focused(window) {
            if self.composing(window, cx) {
                return false;
            }
            if !self.filter.read(cx).value().is_empty() {
                self.filter.update(cx, |f, cx| f.set_value("", window, cx));
                return true;
            }
        } else if window.has_focused_input(cx)
            || window
                .context_stack()
                .iter()
                .any(|context| context.contains("PopupMenu"))
        {
            return false;
        }
        self.leave_page(window, cx);
        true
    }

    /// Run a shortcut or a menu command from anywhere in the window. What covers the
    /// workbench closes first.
    pub(crate) fn run_command(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if command == Command::Palette && self.terminal.is_none() && self.visible_host().is_none() {
            self.toggle_search(window, cx);
            return;
        }
        self.in_workbench(window, cx, move |host, window, cx| {
            host.run_command(command, window, cx)
        });
    }

    /// Show the workbench and act on its host.
    pub(crate) fn in_workbench(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl FnOnce(
            &mut crate::views::host::Host,
            &mut Window,
            &mut Context<crate::views::host::Host>,
        ) + 'static,
    ) {
        let Some(host) = self.workbench_host().cloned() else {
            return;
        };
        // Give focus back now, not on the next frame: a command that opens Settings or
        // another view sets its own focus, and that has to be the last word.
        if self.terminal.is_some()
            && let Some(focus) = self.terminal_return.take()
        {
            focus.focus(window, cx);
        }
        self.close_terminal(window, cx);
        if self.searching {
            self.toggle_search(window, cx);
        }
        self.chooser = None;
        if self.page_open() {
            self.leave_page(window, cx);
        }
        cx.notify();
        // The host reads this workspace, so it runs after this update.
        window.defer(cx, move |window, cx| {
            host.update(cx, |host, cx| act(host, window, cx));
        });
    }

    pub(crate) fn show_inbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_fleet_page(Page::Inbox, window, cx);
    }

    fn show_hosts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cover_workbench(window, cx);
        self.chooser = None;
        self.searching = false;
        self.search_return = None;
        self.page = None;
        if let Some(hosts) = self.parked_hosts.take() {
            self.settings = Some(hosts);
        } else if self.settings.is_none() {
            let selected = cx
                .global::<crate::preferences::HostDirectory>()
                .0
                .iter()
                .find(|host| self.active.as_ref() == Some(&host.id))
                .cloned();
            let hosts = cx.new(|cx| {
                let mut hosts = crate::preferences::Hosts::new(window, cx);
                if selected.is_some() {
                    hosts.select(selected, cx);
                } else {
                    hosts.load_values(cx);
                }
                hosts
            });
            Self::watch_host_order(&hosts, window, cx);
            self.settings = Some(hosts);
        }
        cx.notify();
    }

    pub(super) fn show_fleet_page(
        &mut self,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cover_workbench(window, cx);
        self.page_row = None;
        self.chooser = None;
        self.searching = false;
        self.search_return = None;
        self.close_hosts(cx);
        self.page = Some(page);
        if self.local.is_some() && !self.inventory.contains_key(&None) {
            self.scoped_search = true;
            self.sync_inventory(cx);
        }
        for host in self.inventory.values() {
            host.update(cx, |h, cx| match page {
                Page::Projects => h.refresh_defined(cx),
                Page::Sessions | Page::Inbox => h.load_saved(cx),
            });
        }
        cx.notify();
    }

    pub(super) fn host_strip(
        &self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let radii = gpui_component::window_corner_radii(window, cx);
        let workbench = self.page.is_none() && self.settings.is_none() && !self.searching;
        let tab = |button: gpui_component::button::Button, selected, icon| {
            button
                .icon(icon)
                .flex_shrink_0()
                .rounded(px(kit::CONTROL_RADIUS))
                .border_0()
                .border_b(px(2.))
                .border_color(rgb(if selected { p.accent } else { p.nav }))
        };
        let mut tabs = kit::row()
            .id("workspace-host-tabs")
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .gap(px(kit::SPACE_XS));
        let saved = &cx.global::<crate::preferences::HostDirectory>().0;
        let paired = !saved.is_empty();
        let ids: Vec<_> = saved.iter().map(|host| host.id.clone()).collect();
        let settings = cx
            .try_global::<crate::app::overview::Settings>()
            .cloned()
            .unwrap_or_default();
        for id in tab_order(self.local.is_some(), &ids, &settings) {
            let Some(id) = id else {
                tabs = tabs.child(tab(
                    kit::choice_button(
                        p,
                        "choose-local",
                        "This computer",
                        workbench && self.active.is_none(),
                        true,
                        cx.listener(|s, _, _, cx| {
                            s.set_active(None);
                            s.show_workbench(cx);
                            cx.notify();
                        }),
                    ),
                    workbench && self.active.is_none(),
                    IconName::SquareTerminal,
                ));
                continue;
            };
            let Some(host) = saved.iter().find(|host| host.id == id) else {
                continue;
            };
            let id = Some(id);
            let label = if self.inventory.contains_key(&id) {
                self.host_name(&id, cx)
            } else {
                host.name.clone()
            };
            let selected = self.active == id && workbench;
            let host = host.clone();
            tabs = tabs.child(tab(
                kit::choice_button(
                    p,
                    format!("select-host-{}", host.id),
                    label,
                    selected,
                    true,
                    cx.listener(move |s, _, w, cx| s.select(host.clone(), w, cx)),
                ),
                selected,
                IconName::Globe,
            ));
        }
        let waiting: usize = self.inventory.values().map(|h| h.read(cx).waiting()).sum();
        let visible = self.visible_host().is_some();
        let brand = self
            .active
            .as_ref()
            .and_then(|id| self.hosts.get(id))
            .or(self.local.as_ref())
            .and_then(|host| {
                host.update(cx, |host, cx| host.workspace_brand(p, visible, window, cx))
            });
        let leading = chrome::leading_controls(p, window, cx);
        let trailing = chrome::trailing_controls(p, window, cx);
        chrome::drag_strip("workspace-titlebar", window, cx)
            .flex_shrink_0()
            .h(px(chrome::TITLEBAR_HEIGHT))
            .w_full()
            .bg(rgb(p.nav))
            .border_b_1()
            .border_color(rgb(p.line))
            .rounded_tl(radii.top_left)
            .rounded_tr(radii.top_right)
            .px(px(kit::SPACE_M))
            .gap(px(kit::SPACE_XS))
            .children(leading)
            .children(brand)
            .child(tabs)
            .child(chrome::control_separator(p))
            .child(
                kit::choice_button(
                    p,
                    "manage-hosts",
                    "Hosts",
                    self.settings.is_some()
                        || self.page == Some(Page::Projects)
                        || self.page == Some(Page::Sessions),
                    true,
                    cx.listener(|s, _, w, cx| s.show_hosts(w, cx)),
                )
                .icon(IconName::Globe),
            )
            .when(
                paired || waiting > 0 || self.page == Some(Page::Inbox),
                |bar| {
                    bar.child(kit::choice_button(
                        p,
                        "fleet-inbox",
                        format!("Inbox ({waiting})"),
                        self.page == Some(Page::Inbox),
                        true,
                        cx.listener(|s, _, w, cx| s.show_fleet_page(Page::Inbox, w, cx)),
                    ))
                },
            )
            .children(trailing)
    }

    pub(super) fn fleet_navigation(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let mut nav = kit::row()
            .flex_wrap()
            .gap(px(kit::SPACE_XS))
            .when(self.can_leave_page(cx), |nav| {
                nav.child(
                    kit::toolbar_button(
                        p,
                        "fleet-back",
                        "Back",
                        true,
                        cx.listener(|s, _, w, cx| s.leave_page(w, cx)),
                    )
                    .icon(IconName::ArrowLeft)
                    .tooltip("Back to the session · Esc"),
                )
            })
            .child(kit::choice_button(
                p,
                "fleet-connections",
                "Connections",
                self.settings.is_some(),
                true,
                cx.listener(|s, _, w, cx| s.show_hosts(w, cx)),
            ));
        for (page, id, label) in [
            (Page::Projects, "fleet-projects", "Projects"),
            (Page::Sessions, "fleet-sessions-page", "All sessions"),
        ] {
            nav = nav.child(kit::choice_button(
                p,
                id,
                label,
                self.page == Some(page),
                true,
                cx.listener(move |s, _, w, cx| s.show_fleet_page(page, w, cx)),
            ));
        }
        if self.inventory.contains_key(&self.active) {
            nav = nav.child(kit::toolbar_button(
                p,
                "fleet-routines",
                "Routines",
                true,
                cx.listener(|s, _, w, cx| s.open_routines(s.active.clone(), None, w, cx)),
            ));
        }
        div()
            .w_full()
            .bg(rgb(p.panel))
            .border_b_1()
            .border_color(rgb(p.line))
            .child(kit::page_column().py(px(kit::SPACE_XS)).child(nav))
    }
}

/// The host strip's tabs by host: this computer, then the paired hosts in the
/// order they were paired, unless the operator chose an order.
fn tab_order(
    local: bool,
    saved: &[String],
    choices: &ox_desk_core::overview::choices::Choices,
) -> Vec<Option<String>> {
    let tabs = local
        .then_some(None)
        .into_iter()
        .chain(saved.iter().cloned().map(Some))
        .collect();
    choices.ordered(tabs, |id| id)
}

#[cfg(test)]
mod tests {
    use super::tab_order;
    use ox_desk_core::overview::choices::{Choices, LOCAL};

    fn ids(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn the_strip_follows_the_saved_order_and_otherwise_stays_as_it_was() {
        let saved = ids(&["studio", "laptop", "nas"]);
        let mut choices = Choices::default();
        assert_eq!(
            tab_order(true, &saved, &choices),
            [
                None,
                Some("studio".into()),
                Some("laptop".into()),
                Some("nas".into())
            ]
        );
        choices.order = ids(&["laptop", LOCAL]);
        assert_eq!(
            tab_order(true, &saved, &choices),
            [
                Some("laptop".into()),
                None,
                Some("studio".into()),
                Some("nas".into())
            ]
        );
        // A client-only desktop has no local tab to place.
        assert_eq!(
            tab_order(false, &saved, &choices),
            [
                Some("laptop".into()),
                Some("studio".into()),
                Some("nas".into())
            ]
        );
    }
}
