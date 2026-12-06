//! The same signed PTY review and screen stream used by paired phones.
use super::{FONT, LINE, dimensions, display};
use crate::{
    appearance::{Palette, Step},
    kit::{button, col, danger_button, small},
    platform::hosts::SavedHost,
};
use gpui::{prelude::*, *};
use ox_host_web::{
    client,
    terminal_protocol::{
        Event, Grid, Input, MAX_COLS, MAX_ROWS, MIN_COLS, MIN_ROWS, OpenTerminal, TerminalKey,
    },
};
use std::io;

#[derive(Clone)]
enum Host {
    Local,
    Paired(SavedHost),
}

impl Host {
    async fn terminal(self, request: OpenTerminal) -> io::Result<Channels> {
        match self {
            Self::Paired(host) => host.client()?.terminal(request).await,
            Self::Local => {
                let paths = ox_host_service::Paths::discover()?;
                ox_host_service::ensure_running(&paths)?;
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
                loop {
                    match client::local_terminal(&paths.state_dir, request.clone()).await {
                        Err(error)
                            if matches!(
                                error.kind(),
                                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                            ) && std::time::Instant::now() < deadline =>
                        {
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        }
                        result => return result,
                    }
                }
            }
        }
    }
}

type Channels = (flume::Sender<Input>, flume::Receiver<Event>);

#[path = "workspace.rs"]
mod workspace;
pub(crate) use workspace::{open, open_local};

struct Panel {
    focus: FocusHandle,
    session: Option<String>,
    finished: bool,
    split: bool,
    managed: bool,
    input: Option<flume::Sender<Input>>,
    preview: Option<String>,
    running: bool,
    grid: Option<Grid>,
    scroll_remainder: f32,
    status: String,
    size: Option<(u16, u16)>,
}
impl Panel {
    fn connect(&mut self, host: Host, request: OpenTerminal, cx: &mut Context<Self>) {
        let task =
            cx.background_spawn(async move { client::runtime()?.block_on(host.terminal(request)) });
        cx.spawn(async move |this, cx| {
            let (input, events) = match task.await {
                Ok(pair) => pair,
                Err(e) => {
                    let _ = this.update(cx, |s, cx| {
                        s.status = e.to_string();
                        s.finished = true;
                        cx.notify()
                    });
                    return;
                }
            };
            if this.update(cx, |s, _| s.input = Some(input)).is_err() {
                return;
            }
            let mut finished = false;
            while let Ok(v) = events.recv_async().await {
                let end = matches!(v, Event::Exit { .. } | Event::Error { .. });
                if this
                    .update(cx, |s, cx| {
                        match v {
                            Event::Session { session } => s.session = Some(session.id),
                            Event::Sessions { .. } | Event::Closed { .. } | Event::Unknown(_) => {
                                return;
                            }
                            Event::Review { review, cwd } => {
                                s.preview = Some(review);
                                s.status = format!("Run on host · {}", cwd.display());
                            }
                            Event::Running { running } => {
                                s.running = running;
                                s.status.clear();
                            }
                            Event::Viewport(viewport) => {
                                s.grid = Some(viewport.grid);
                            }
                            Event::Error { error } => s.status = error,
                            Event::Exit { exit } => {
                                s.status = exit.map_or_else(
                                    || "Terminal closed".into(),
                                    |n| format!("Exited with status {n}"),
                                )
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
                if end {
                    finished = true;
                    break;
                }
            }
            let _ = this.update(cx, |s, cx| {
                if !finished {
                    s.status = "Host terminal disconnected".into();
                }
                s.running = false;
                s.finished = true;
                s.preview = None;
                s.input = None;
                cx.notify()
            });
        })
        .detach()
    }
    fn send(&mut self, frame: Input) -> bool {
        self.input
            .as_ref()
            .is_some_and(|tx| tx.try_send(frame).is_ok())
    }
    fn key(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.running {
            return;
        }
        let k = &e.keystroke;
        let m = k.modifiers;
        let frame = if k.key == "v" && (m.platform || m.control && m.shift) {
            let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
                return;
            };
            let frame = Input::Paste { text };
            if !frame.fits_frame() {
                self.status =
                    "The clipboard text is too large for this terminal connection.".into();
                cx.notify();
                return;
            }
            frame
        } else if m.platform {
            return;
        } else {
            let event = TerminalKey {
                name: k.key.clone(),
                text: k.key_char.clone(),
                shift: m.shift,
                control: m.control,
                alt: m.alt,
                repeat: e.is_held,
            };
            if !event.fits_frame() {
                return;
            }
            Input::Key { event }
        };
        if !self.send(frame) {
            self.status = "Terminal input is full.".into();
            cx.notify();
        }
        self.scroll_remainder = 0.;
        cx.stop_propagation();
    }
}
impl Render for Panel {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::platform::layout_probe::begin_frame(w, "OX Terminal", || {
            serde_json::json!({
                "reviewing": self.preview.is_some(),
                "running": self.running,
                "exited": self.finished,
                "status": self.status,
            })
        });
        let p = Palette::get(cx);
        let mut content = col()
            .flex_1()
            .min_h_0()
            .p_3()
            .gap_2()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key));
        if !self.status.is_empty() {
            content = content.child(small(p, self.status.clone()));
        }
        if let Some(preview) = self.preview.clone() {
            content = content.child(preview).child(button(
                p,
                "start-remote-terminal",
                "Run",
                true,
                true,
                cx.listener(|s, _, w, cx| {
                    if s.send(Input::Run) {
                        s.preview = None;
                        s.status = "Starting…".into();
                    }
                    s.focus.focus(w, cx);
                    cx.notify()
                }),
            ));
        }
        if self.finished {
            content = content.child(button(
                p,
                "terminal-close",
                "Close",
                false,
                true,
                |_, w, _| {
                    w.remove_window();
                },
            ));
        }
        if self.managed && self.running {
            content = content.child(danger_button(
                p,
                "close-terminal",
                "Close terminal",
                true,
                cx.listener(|s, _, _, cx| {
                    if !s.send(Input::Close) {
                        s.status = "Could not send Close to the host.".into();
                    }
                    cx.notify();
                }),
            ));
        }
        let font = font(FONT);
        let font_size = p.text(Step::Ui);
        let width = display::cell_advance(cx, &font, font_size);
        if self.running {
            let (rows, cols) = dimensions(w, width);
            // A split allocates half of the workspace width to each pane.
            let cols = if self.split {
                cols.saturating_sub(2) / 2
            } else {
                cols
            };
            let rows = if self.managed {
                rows.saturating_sub(4)
            } else {
                rows
            };
            let sz = (
                rows.clamp(MIN_ROWS, MAX_ROWS),
                cols.clamp(MIN_COLS, MAX_COLS),
            );
            if self.size != Some(sz)
                && self.send(Input::Resize {
                    rows: sz.0,
                    cols: sz.1,
                })
            {
                self.size = Some(sz);
            }
        }
        col().size_full().child(
            content.child(
                col()
                    .id("remote-terminal-grid")
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .font_family(FONT)
                    .text_size(p.text(Step::Ui))
                    .line_height(px(LINE))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _, w, cx| s.focus.focus(w, cx)),
                    )
                    .on_scroll(cx.listener(|s, e: &ScrollEvent, _, _| {
                        if !s.running {
                            return;
                        }
                        s.scroll_remainder -= f32::from(e.delta.pixel_delta(px(LINE)).y) / LINE;
                        let rows =
                            (s.scroll_remainder as i16).clamp(-(MAX_ROWS as i16), MAX_ROWS as i16);
                        if rows != 0 && s.send(Input::Scroll { rows }) {
                            s.scroll_remainder = s.scroll_remainder.fract();
                        }
                    }))
                    .children(self.grid.as_ref().map(|grid| {
                        display::view(
                            grid,
                            [p.fg, p.bg, p.accent],
                            font,
                            font_size,
                            size(width, px(LINE)),
                        )
                    })),
            ),
        )
    }
}
