//! Tabs and splits for terminals on one host.
use super::{Host, Panel};
use crate::{
    appearance::Palette,
    kit::{button, choice_button, col, row, small},
    platform::hosts::SavedHost,
};
use gpui::{prelude::*, *};
use gpui_component::Root;
use ox_host_web::{
    client,
    terminal_protocol::{OpenTerminal, TerminalSession},
};

pub(crate) fn open(host: SavedHost, request: OpenTerminal, cx: &mut App) -> Result<(), String> {
    let title = format!("OX Terminal · {}", host.name);
    open_workspace(Host::Paired(host), request, title, cx)
}

pub(crate) fn open_local(project: std::path::PathBuf, cx: &mut App) -> Result<(), String> {
    open_workspace(
        Host::Local,
        OpenTerminal::Shell { project },
        "OX Terminal".into(),
        cx,
    )
}

fn open_workspace(
    host: Host,
    request: OpenTerminal,
    title: String,
    cx: &mut App,
) -> Result<(), String> {
    let embedded_host = host.clone();
    let embedded_request = request.clone();
    let embedded_title = title.clone();
    if crate::app::queue_terminal(cx, move |window, cx| {
        cx.new(|cx| {
            Workspace::new(
                embedded_host,
                embedded_request,
                embedded_title,
                true,
                window,
                cx,
            )
        })
    }) {
        return Ok(());
    }
    let bounds = Bounds::centered(None, size(px(800.), px(490.)), cx);
    cx.open_window(
        crate::chrome::window_options(
            title.clone(),
            bounds,
            Some(size(px(360.), px(230.))),
            Some("dev.ox.desktop"),
        ),
        move |window, cx| {
            crate::appearance::observe_window(window);
            crate::chrome::observe_window(window);
            let workspace = cx.new(|cx| Workspace::new(host, request, title, false, window, cx));
            cx.new(|cx| Root::new(workspace, window, cx))
        },
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub(crate) struct Workspace {
    embedded: bool,
    title: String,
    host: Host,
    request: OpenTerminal,
    tabs: Vec<Entity<Panel>>,
    active: usize,
    split: Option<usize>,
    available: Vec<TerminalSession>,
    status: Option<String>,
    loading: bool,
}

impl Workspace {
    fn new(
        host: Host,
        request: OpenTerminal,
        title: String,
        embedded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut workspace = Self {
            embedded,
            title,
            host,
            request,
            tabs: Vec::new(),
            active: 0,
            split: None,
            available: Vec::new(),
            status: None,
            loading: false,
        };
        if workspace.persisted() {
            workspace.list(true, window, cx);
        } else {
            workspace.add(workspace.request.clone(), window, cx);
        }
        workspace
    }

    fn new_target(&self, cx: &App) -> OpenTerminal {
        let session = self.tabs.get(self.active).and_then(|tab| {
            let panel = tab.read(cx);
            if panel.finished || !panel.running {
                return None;
            }
            panel.session.as_ref()
        });
        session.map_or_else(
            || self.request.clone(),
            |id| OpenTerminal::ShellFrom {
                session: id.clone(),
            },
        )
    }

    fn persisted(&self) -> bool {
        self.request.is_shell() || matches!(self.request, OpenTerminal::NativeSession { .. })
    }

    fn list(&mut self, initial: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = true;
        self.status = None;
        let host = self.host.clone();
        let task = cx.background_spawn(async move {
            client::runtime()?.block_on(async {
                let (input, events) = host.terminal(OpenTerminal::List).await?;
                client::list_terminal_reply(input, events).await
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.loading = false;
                match result {
                    Ok(sessions) => {
                        s.available = sessions;
                        if initial {
                            s.available.retain(|session| session.matches(&s.request));
                        }
                    }
                    Err(error) if !initial => s.status = Some(error.to_string()),
                    Err(_) => {}
                }
                if initial && s.available.is_empty() {
                    s.add(s.new_target(cx), w, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn add(&mut self, request: OpenTerminal, window: &mut Window, cx: &mut Context<Self>) {
        let session = match &request {
            OpenTerminal::Attach { session } => Some(session.clone()),
            _ => None,
        };
        if let Some(index) = session.as_ref().and_then(|id| {
            self.tabs.iter().position(|tab| {
                let panel = tab.read(cx);
                !panel.finished && panel.session.as_ref() == Some(id)
            })
        }) {
            self.available.clear();
            self.select(index, window, cx);
            return;
        }
        let host = self.host.clone();
        let panel = cx.new(|cx| {
            let focus = cx.focus_handle();
            let mut panel = Panel {
                focus,
                input: None,
                session,
                finished: false,
                preview: None,
                running: false,
                grid: None,
                grid_sequence: 0,
                display: super::display::Display::default(),
                scroll_remainder: 0.,
                status: "Connecting…".into(),
                size: None,
                pending_paste: None,
                clipboard_request: None,
                allow_clipboard_reads: false,
                theme: None,
                focused: None,
                reporting_focus: None,
                title: None,
                pointer: Default::default(),
                split: false,
                managed: self.persisted(),
            };
            panel.connect(host, request, window, cx);
            panel
        });
        cx.observe(&panel, |_, _, cx| cx.notify()).detach();
        self.tabs.push(panel);
        self.available.clear();
        self.select(self.tabs.len() - 1, window, cx);
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.active != index
            && let Some(previous) = self.tabs.get(self.active)
        {
            previous.update(cx, |panel, cx| {
                panel.report_focus(false, cx);
                cx.notify();
            });
        }
        if self.split == Some(index) {
            self.split = Some(self.active);
        }
        self.active = index;
        self.tabs[index].update(cx, |panel, cx| {
            panel.size = None;
            panel.focus.focus(window, cx);
            cx.notify();
        });
        cx.notify();
    }

    fn detach(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tabs.remove(self.active);
        self.split = None;
        if !self.tabs.is_empty() {
            self.select(self.active.min(self.tabs.len() - 1), window, cx);
        }
        cx.notify();
    }

    fn navigation(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        row()
            .flex_wrap()
            .children(self.tabs.iter().enumerate().map(|(index, pane)| {
                choice_button(
                    p,
                    ("terminal-tab", index),
                    pane.read(cx)
                        .title
                        .clone()
                        .unwrap_or_else(|| format!("Terminal {}", index + 1)),
                    self.active == index,
                    true,
                    cx.listener(move |s, _, w, cx| s.select(index, w, cx)),
                )
            }))
            .when(self.request.is_shell() || self.tabs.is_empty(), |bar| {
                bar.child(button(
                    p,
                    "new-terminal",
                    "New terminal",
                    false,
                    !self.loading,
                    cx.listener(|s, _, w, cx| s.add(s.new_target(cx), w, cx)),
                ))
            })
            .child(button(
                p,
                "list-terminals",
                "Running terminals",
                false,
                !self.loading,
                cx.listener(|s, _, w, cx| s.list(false, w, cx)),
            ))
            .when(!self.tabs.is_empty(), |bar| {
                bar.child(button(
                    p,
                    "detach-terminal",
                    "Detach tab",
                    false,
                    true,
                    cx.listener(|s, _, w, cx| s.detach(w, cx)),
                ))
            })
            .when(
                self.tabs.len() > 1 || (self.request.is_shell() && !self.tabs.is_empty()),
                |bar| {
                    bar.child(button(
                        p,
                        "split-terminal",
                        if self.split.is_some() {
                            "Unsplit"
                        } else {
                            "Split"
                        },
                        false,
                        true,
                        cx.listener(|s, _, w, cx| {
                            if s.split.take().is_none() {
                                let other = s.active;
                                if s.tabs.len() == 1 {
                                    s.add(s.new_target(cx), w, cx);
                                } else {
                                    s.select((other + 1) % s.tabs.len(), w, cx);
                                }
                                s.split = Some(other);
                            }
                            cx.notify();
                        }),
                    ))
                },
            )
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::get(cx);
        let mut panes = row().flex_1().min_h_0().gap_1().overflow_hidden();
        for index in self
            .split
            .into_iter()
            .chain((!self.tabs.is_empty()).then_some(self.active))
        {
            let tab = &self.tabs[index];
            let split = self.split.is_some();
            if tab.read(cx).split != split {
                tab.update(cx, |pane, cx| {
                    pane.split = split;
                    cx.notify();
                });
            }
            panes = panes.child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(tab.clone()),
            );
        }
        col()
            .size_full()
            .bg(rgb(p.bg))
            .text_color(rgb(p.fg))
            .when(!self.embedded, |view| {
                view.child(crate::chrome::secondary_titlebar(
                    p,
                    "remote-terminal-titlebar",
                    self.title.clone(),
                    None,
                    window,
                    cx,
                ))
            })
            .when(self.persisted(), |view| view.child(self.navigation(p, cx)))
            .children(self.status.as_ref().map(|status| small(p, status.clone())))
            .when(self.loading, |view| {
                view.child(small(p, "Finding terminals…"))
            })
            .children(self.available.iter().enumerate().map(|(index, info)| {
                let id = info.id.clone();
                button(
                    p,
                    ("attach-terminal", index),
                    format!(
                        "Resume terminal {} · {}",
                        index + 1,
                        info.working_directory
                            .as_ref()
                            .unwrap_or(&info.cwd)
                            .display()
                    ),
                    false,
                    true,
                    cx.listener(move |s, _, w, cx| {
                        s.add(
                            OpenTerminal::Attach {
                                session: id.clone(),
                            },
                            w,
                            cx,
                        );
                    }),
                )
            }))
            .child(panes)
    }
}
