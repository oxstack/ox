//! The host strip stays in the same place as the workbench changes underneath it.
use super::{Workspace, fleet::Page};
use crate::{appearance::Palette, chrome, kit};
use gpui::{prelude::*, *};
use gpui_component::IconName;

impl Workspace {
    fn show_hosts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chooser = None;
        self.searching = false;
        self.search_return = None;
        self.page = None;
        if self.settings.is_none() {
            let selected = cx
                .global::<crate::preferences::HostDirectory>()
                .0
                .iter()
                .find(|host| self.active.as_ref() == Some(&host.id))
                .cloned();
            self.settings = Some(cx.new(|cx| {
                let mut hosts = crate::preferences::Hosts::new(window, cx);
                if selected.is_some() {
                    hosts.select(selected, cx);
                }
                hosts
            }));
        }
        cx.notify();
    }

    pub(super) fn show_fleet_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.chooser = None;
        self.searching = false;
        self.search_return = None;
        self.settings = None;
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
        if self.local.is_some() {
            tabs = tabs.child(tab(
                kit::choice_button(
                    p,
                    "choose-local",
                    "This computer",
                    workbench && self.active.is_none(),
                    true,
                    cx.listener(|s, _, _, cx| {
                        s.set_active(None);
                        s.settings = None;
                        s.page = None;
                        cx.notify();
                    }),
                ),
                workbench && self.active.is_none(),
                IconName::SquareTerminal,
            ));
        }
        let saved = &cx.global::<crate::preferences::HostDirectory>().0;
        let paired = !saved.is_empty();
        for host in saved {
            let id = Some(host.id.clone());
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
                        cx.listener(|s, _, _, cx| s.show_fleet_page(Page::Inbox, cx)),
                    ))
                },
            )
            .children(trailing)
    }

    pub(super) fn fleet_navigation(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let mut nav = kit::row()
            .flex_wrap()
            .gap(px(kit::SPACE_XS))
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
                cx.listener(move |s, _, _, cx| s.show_fleet_page(page, cx)),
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
