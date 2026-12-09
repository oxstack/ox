//! Browse directories on a paired session host and register the selected scope.
use crate::{
    appearance::Palette,
    kit::{button, col, small},
    platform::hosts::{Folders, SavedHost},
};
use gpui::{prelude::*, *};
use gpui_component::{
    Root,
    input::{Input, InputState},
};
use ox_desk_core::store::Route;
use std::path::PathBuf;

type OnChoose = Box<dyn FnOnce(PathBuf, Route, &mut App)>;
pub(crate) fn open(
    host: SavedHost,
    route: Option<Route>,
    on_choose: impl FnOnce(PathBuf, Route, &mut App) + 'static,
    cx: &mut App,
) -> Result<(), String> {
    let title = format!("Open project on {}", host.name);
    let bounds = Bounds::centered(None, size(px(560.), px(480.)), cx);
    cx.open_window(
        crate::chrome::window_options(
            title.clone(),
            bounds,
            Some(size(px(360.), px(320.))),
            Some("dev.ox.desktop"),
        ),
        move |w, cx| {
            crate::appearance::observe_window(w);
            crate::chrome::observe_window(w);
            let view = cx.new(|cx| {
                cx.observe_window_activation(w, |_, _, cx| cx.notify())
                    .detach();
                let mut picker = Picker {
                    title,
                    host,
                    route,
                    listing: None,
                    show_hidden: false,
                    new_folder: None,
                    can_create: false,
                    busy: false,
                    error: None,
                    on_choose: Some(Box::new(on_choose)),
                };
                picker.browse(None, false, cx);
                picker.learn_capabilities(cx);
                picker
            });
            cx.new(|cx| Root::new(view, w, cx))
        },
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}
struct Picker {
    title: String,
    host: SavedHost,
    route: Option<Route>,
    listing: Option<Folders>,
    show_hidden: bool,
    new_folder: Option<Entity<InputState>>,
    /// The host lists `host_protocol::CREATE_FOLDER`. "New folder" stays hidden
    /// until it does, so an older host never offers a request it refuses.
    can_create: bool,
    busy: bool,
    error: Option<String>,
    on_choose: Option<OnChoose>,
}
impl Picker {
    fn learn_capabilities(&mut self, cx: &mut Context<Self>) {
        let host = self.host.clone();
        let task = cx.background_spawn(async move { host.capabilities() });
        cx.spawn(async move |this, cx| {
            let caps = task.await.unwrap_or_default();
            let _ = this.update(cx, |s, cx| {
                s.can_create = caps
                    .iter()
                    .any(|c| c == ox_desk_core::host_protocol::CREATE_FOLDER);
                cx.notify();
            });
        })
        .detach();
    }
    fn browse(&mut self, path: Option<PathBuf>, more: bool, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let host = self.host.clone();
        let route = self.route.clone();
        let show_hidden = self.show_hidden;
        let cursor = if more {
            self.listing
                .as_ref()
                .and_then(|l| l.folders.last().cloned())
        } else {
            None
        };
        let task = cx.background_spawn(async move {
            let listing = host.folders_with_options(path, cursor, show_hidden)?;
            let route = match route {
                Some(route) => route,
                None => {
                    let snapshot = host.snapshot().map_err(std::io::Error::other)?;
                    if snapshot.chatgpt_account.is_some() {
                        Route::CODEX_SUBSCRIPTION
                    } else if snapshot.claude_account {
                        ox_desk_core::runtime::Runtime::Claude.route(None)
                    } else if let Some(m) = snapshot.models.first() {
                        ox_desk_core::runtime::Runtime::Codex.route(Some(m.clone()))
                    } else {
                        ox_desk_core::runtime::Runtime::Claude.route(None)
                    }
                }
            };
            Ok::<_, std::io::Error>((listing, route))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.busy = false;
                match result {
                    Ok((mut page, route)) => {
                        if more
                            && let Some(prev) = &mut s.listing
                            && page.path == prev.path
                        {
                            prev.folders.append(&mut page.folders);
                            prev.more = page.more;
                        } else {
                            s.listing = Some(page)
                        }
                        s.route = Some(route);
                    }
                    Err(e) => s.error = Some(e.to_string()),
                }
                cx.notify()
            });
        })
        .detach();
        cx.notify();
    }
    fn create_folder(&mut self, name: String, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(parent) = self.listing.as_ref().map(|p| p.path.clone()) else {
            return;
        };
        if let Some(why) = ox_desk_core::host_protocol::folder_name_error(&name) {
            self.error = Some(why.into());
            cx.notify();
            return;
        }
        let trimmed = name.trim().to_owned();
        self.busy = true;
        self.error = None;
        let host = self.host.clone();
        let task = cx.background_spawn(async move { host.create_folder(parent, trimmed) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.busy = false;
                match result {
                    Ok(path) => {
                        s.new_folder = None;
                        s.browse(Some(path), false, cx);
                    }
                    Err(e) => {
                        s.error = Some(e.to_string());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }
    fn choose(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(page) = &self.listing else { return };
        let Some(route) = self.route.clone() else {
            return;
        };
        let host = self.host.clone();
        let path = page.path.clone();
        let task = cx
            .background_spawn(async move { host.choose(&path, &route).map(|path| (path, route)) });
        self.busy = true;
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.busy = false;
                match result {
                    Ok((path, route)) => {
                        if let Some(done) = s.on_choose.take() {
                            done(path, route, cx)
                        }
                        w.remove_window();
                    }
                    Err(e) => {
                        s.error = Some(e.to_string());
                        cx.notify()
                    }
                }
            });
        })
        .detach();
        cx.notify()
    }
}
impl Render for Picker {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::get(cx);
        let mut panel = col()
            .id("host-folder-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .gap_2();
        if let Some(page) = &self.listing {
            panel = panel
                .child(crate::preferences::layout::heading(
                    p,
                    self.host.name.clone(),
                ))
                .child(small(p, page.path.display().to_string()));
            let mut actions = crate::kit::row().flex_wrap().gap(px(crate::kit::SPACE_S));
            if let Some(parent) = page.parent.clone() {
                actions = actions.child(crate::kit::toolbar_button(
                    p,
                    "folder-parent",
                    "Up one folder",
                    !self.busy,
                    cx.listener(move |s, _, _, cx| s.browse(Some(parent.clone()), false, cx)),
                ));
            }
            let current_path = page.path.clone();
            actions = actions.child(crate::kit::toolbar_button(
                p,
                "folder-show-hidden",
                if self.show_hidden {
                    "Hide dotfiles"
                } else {
                    "Show dotfiles"
                },
                !self.busy,
                cx.listener(move |s, _, _, cx| {
                    s.show_hidden = !s.show_hidden;
                    s.browse(Some(current_path.clone()), false, cx);
                }),
            ));
            if self.can_create {
                actions = actions.child(crate::kit::toolbar_button(
                    p,
                    "folder-new",
                    "New folder",
                    !self.busy,
                    cx.listener(|s, _, window, cx| {
                        if s.new_folder.is_none() {
                            let input =
                                cx.new(|cx| InputState::new(window, cx).placeholder("Folder name"));
                            input.read(cx).focus_handle(cx).focus(window, cx);
                            s.new_folder = Some(input);
                            cx.notify();
                        }
                    }),
                ));
            }
            panel = panel.child(actions.child(button(
                p,
                "open-folder",
                "Open this folder",
                true,
                !self.busy,
                cx.listener(|s, _, w, cx| s.choose(w, cx)),
            )));
            if let Some(input) = self.new_folder.clone().filter(|_| self.can_create) {
                let save_input = input.clone();
                panel = panel.child(
                    crate::kit::row()
                        .flex_wrap()
                        .gap(px(crate::kit::SPACE_S))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(160.))
                                .child(Input::new(&input).disabled(self.busy)),
                        )
                        .child(button(
                            p,
                            "folder-new-create",
                            "Create",
                            false,
                            !self.busy,
                            cx.listener(move |s, _, _, cx| {
                                let name = save_input.read(cx).value().to_string();
                                s.create_folder(name, cx);
                            }),
                        ))
                        .child(button(
                            p,
                            "folder-new-cancel",
                            "Cancel",
                            false,
                            !self.busy,
                            cx.listener(|s, _, _, cx| {
                                s.new_folder = None;
                                cx.notify();
                            }),
                        )),
                );
            }
            for (i, name) in page.folders.iter().enumerate() {
                let path = page.path.join(name);
                panel = panel.child(
                    crate::kit::nav_row(
                        ("folder", i),
                        name.clone(),
                        crate::kit::ROW_HEIGHT,
                        !self.busy,
                        cx.listener(move |s, _, _, cx| s.browse(Some(path.clone()), false, cx)),
                    )
                    .child(
                        crate::kit::row()
                            .w_full()
                            .gap(px(crate::kit::SPACE_S))
                            .child(
                                gpui_component::Icon::new(gpui_component::IconName::Folder)
                                    .size(px(16.)),
                            )
                            .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                            .child(crate::kit::small(p, "›")),
                    ),
                );
            }
            if page.more {
                let path = page.path.clone();
                panel = panel.child(button(
                    p,
                    "more-folders",
                    "More folders",
                    false,
                    !self.busy,
                    cx.listener(move |s, _, _, cx| s.browse(Some(path.clone()), true, cx)),
                ));
            }
        }
        if self.busy {
            panel = panel.child(small(p, "Loading…"));
        }
        if let Some(e) = &self.error {
            panel = panel
                .child(crate::kit::banner_tone_dismiss(
                    p,
                    "remote-project-error",
                    "remote-project-error-dismiss",
                    p.error,
                    e.clone(),
                    cx.listener(|s, _, _, cx| {
                        s.error = None;
                        cx.notify();
                    }),
                ))
                .child(button(
                    p,
                    "retry-folders",
                    "Retry",
                    false,
                    !self.busy,
                    cx.listener(|s, _, _, cx| {
                        s.browse(s.listing.as_ref().map(|p| p.path.clone()), false, cx)
                    }),
                ));
        }
        col()
            .size_full()
            .bg(rgb(p.bg))
            .text_color(rgb(p.fg))
            .child(crate::chrome::secondary_titlebar(
                p,
                "remote-project-titlebar",
                self.title.clone(),
                None,
                w,
                cx,
            ))
            .child(panel)
    }
}
