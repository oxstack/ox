//! A user-operated local PTY. No host protocol, conversation or telemetry uses its input/output.
use crate::appearance::Step;
#[path = "../../common/terminal_view.rs"]
mod display;
#[path = "../../common/terminal_input.rs"]
mod input;
mod remote;
use ox_pty as pty;
pub(crate) use remote::{open as open_remote, open_local as open_host_shell};

use crate::{
    appearance::Palette,
    kit::{button, col, row, small},
};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::Root;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

pub use ox_pty::TerminalCommand;
type OnExit = Box<dyn FnOnce(Option<i32>, &mut App)>;
pub fn open(
    project: PathBuf,
    command: Option<TerminalCommand>,
    on_exit: impl FnOnce(Option<i32>, &mut App) + 'static,
    cx: &mut App,
) -> Result<(), String> {
    open_panel(project, command, Box::new(|| Ok(())), Box::new(on_exit), cx)
}
fn open_panel(
    project: PathBuf,
    command: Option<TerminalCommand>,
    prepare: pty::Check,
    on_exit: OnExit,
    cx: &mut App,
) -> Result<(), String> {
    if !project.is_absolute() {
        return Err("The terminal needs an absolute project path.".into());
    }
    let shell = command.is_none();
    let mut command = command.unwrap_or_else(TerminalCommand::shell);
    command.resolve()?;
    let preview = if shell {
        String::new()
    } else {
        command.preview()?
    };
    let bounds = Bounds::centered(None, size(px(800.), px(490.)), cx);
    cx.open_window(
        crate::chrome::window_options(
            "OX Terminal",
            bounds,
            Some(size(px(360.), px(230.))),
            Some("dev.ox.desktop"),
        ),
        move |window, cx| {
            crate::appearance::observe_window(window);
            crate::chrome::observe_window(window);
            let view = cx.new(|cx| {
                cx.observe_window_activation(window, |_, _, cx| cx.notify())
                    .detach();
                let focus = cx.focus_handle();
                focus.focus(window, cx);
                cx.on_release(|s: &mut Panel, cx| {
                    s.terminal.take();
                    if let Some(callback) = s.on_exit.take() {
                        callback(None, cx);
                    }
                })
                .detach();
                let mut panel = Panel {
                    project,
                    command,
                    preview,
                    shell,
                    prepare: Some(prepare),
                    on_exit: Some(on_exit),
                    focus,
                    screen: None,
                    terminal: None,
                    status: None,
                    pending_paste: None,
                    scroll_remainder: 0.,
                    size: None,
                };
                if shell {
                    panel.run(window, cx);
                }
                panel
            });
            cx.new(|cx| Root::new(view, window, cx))
        },
    )
    .map_err(|e| e.to_string())?;
    cx.activate(true);
    Ok(())
}

struct Panel {
    project: PathBuf,
    command: TerminalCommand,
    preview: String,
    shell: bool,
    prepare: Option<pty::Check>,
    on_exit: Option<OnExit>,
    focus: FocusHandle,
    screen: Option<Arc<Mutex<pty::Screen>>>,
    terminal: Option<pty::Terminal>,
    status: Option<String>,
    pending_paste: Option<String>,
    scroll_remainder: f32,
    size: Option<pty::Size>,
}

const LINE: f32 = 18.;
const FONT: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "monospace"
};

fn dimensions(window: &Window, width: Pixels) -> pty::Size {
    let viewport = window.viewport_size();
    (
        ((f32::from(viewport.height) - 69.) / LINE).clamp(2., 100.) as u16,
        ((f32::from(viewport.width) - 24.) / f32::from(width)).clamp(8., 240.) as u16,
    )
}

fn grid_dimensions(bounds: Size<Pixels>, cell_width: Pixels, padding: Pixels) -> pty::Size {
    (
        (f32::from(bounds.height - padding) / LINE).clamp(2., 100.) as u16,
        (f32::from(bounds.width - padding) / f32::from(cell_width)).clamp(8., 240.) as u16,
    )
}

impl Panel {
    fn measure_grid(&self, cell_width: Pixels, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity().downgrade();
        let current_size = self.size;
        canvas(
            move |bounds, window, cx| {
                let size = grid_dimensions(bounds.size, cell_width, px(24.));
                if current_size == Some(size) {
                    return;
                }
                let view = view.clone();
                window.defer(cx, move |_, cx| {
                    let _ = view.update(cx, |panel, _| {
                        if panel.size != Some(size)
                            && let Some(tty) = &panel.terminal
                        {
                            tty.resize(size);
                            panel.size = Some(size);
                        }
                    });
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prepare) = self.prepare.take() else {
            return;
        };
        let start = if self.shell {
            pty::Terminal::start_shell
        } else {
            pty::Terminal::start
        };
        match start(
            self.project.clone(),
            self.command.clone(),
            prepare,
            dimensions(
                window,
                display::cell_advance(cx, &font(FONT), Palette::get(cx).text(Step::Ui)),
            ),
        ) {
            Ok((terminal, screen, updates)) => {
                if crate::platform::layout_probe::active() {
                    // Lets a window test type a password only once echo is off.
                    terminal.observe_echo();
                }
                self.terminal = Some(terminal);
                self.screen = Some(screen.clone());
                self.focus.focus(window, cx);
                let callback = self.on_exit.take();
                cx.spawn(async move |view, cx| {
                    while updates.recv_async().await.is_ok() {
                        let outcome = screen.lock().unwrap().outcome.clone();
                        if let Some(outcome) = outcome {
                            let code = outcome.clone().ok().flatten();
                            let _ = view.update(cx, |s, cx| {
                                s.terminal = None;
                                s.pending_paste = None;
                                s.status = Some(match outcome {
                                    Ok(Some(c)) => format!("Exited with status {c}"),
                                    Ok(None) => "Terminal closed".into(),
                                    Err(e) => e,
                                });
                                cx.notify();
                            });
                            if let Some(callback) = callback {
                                cx.update(|cx| callback(code, cx));
                            }
                            break;
                        }
                        let _ = view.update(cx, |_, cx| cx.notify());
                        cx.background_executor()
                            .timer(Duration::from_millis(16))
                            .await;
                    }
                })
                .detach();
            }
            Err(e) => {
                self.status = Some(e.to_string());
                if let Some(callback) = self.on_exit.take() {
                    callback(None, cx);
                }
            }
        }
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let behavior = cx.global::<crate::preferences::behavior::Active>().0;
        let (Some(_), Some(screen)) = (&self.terminal, &self.screen) else {
            return;
        };
        match input::key(event, behavior.terminal_option_as_alt, false, false) {
            input::Input::Paste => {
                let Some(text) = input::clipboard(cx) else {
                    return;
                };
                let bracketed = screen.lock().unwrap().input_modes().bracketed_paste;
                if input::confirm_paste(behavior.terminal_confirm_multiline_paste, bracketed, &text)
                {
                    self.pending_paste = Some(text);
                    cx.notify();
                } else {
                    self.paste(&text, cx);
                }
            }
            input::Input::Key(key) => {
                let bytes = screen.lock().unwrap().encode_key(pty::KeyEvent {
                    key: &key.name,
                    utf8: key.text.as_deref(),
                    shift: key.shift,
                    control: key.control,
                    alt: key.alt,
                    platform: false,
                    repeat: key.repeat,
                });
                match bytes {
                    Ok(bytes) if !bytes.is_empty() => self.send(bytes, false, cx),
                    _ => return,
                }
            }
            input::Input::Copy | input::Input::Ignore => return,
        }
        cx.stop_propagation();
    }

    fn paste(&mut self, text: &str, cx: &mut Context<Self>) {
        let Some(screen) = &self.screen else { return };
        let bytes = screen.lock().unwrap().input_modes().encode_paste(text);
        self.send(bytes, true, cx);
    }

    fn send(&mut self, bytes: Vec<u8>, paste: bool, cx: &mut Context<Self>) {
        let (Some(tty), Some(screen)) = (&self.terminal, &self.screen) else {
            return;
        };
        let accepted = if paste {
            tty.send_paste(bytes)
        } else {
            tty.send(bytes)
        };
        if accepted {
            let _ = screen.lock().unwrap().scroll_to_bottom();
            self.scroll_remainder = 0.;
        } else {
            self.status = Some("Terminal input is full. Try again.".into());
        }
        cx.notify();
    }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::platform::layout_probe::begin_frame(window, "OX Terminal", || {
            serde_json::json!({
                "reviewing": self.prepare.is_some(),
                "running": self.terminal.is_some(),
                // The command ran and ended (or failed to start) and Close is shown.
                "exited": self.prepare.is_none() && self.terminal.is_none(),
                "status": self.status,
                "echo": self.screen.as_ref().and_then(|s| s.lock().unwrap().echo),
            })
        });
        let p = Palette::get(cx);
        let mut body = col()
            .id("terminal-panel")
            .size_full()
            .bg(rgb(p.bg))
            .text_color(rgb(p.fg))
            .overflow_hidden();
        if let Some(screen) = &self.screen {
            let font = font(FONT);
            let font_size = p.text(Step::Ui);
            let width = display::cell_advance(cx, &font, font_size);
            let grid = screen.lock().unwrap().grid().ok();
            let status = self
                .status
                .clone()
                .unwrap_or_else(|| self.project.display().to_string());
            let header = crate::chrome::secondary_titlebar(
                p,
                "terminal-live-titlebar",
                status,
                Some(
                    button(p, "terminal-close", "Close", false, true, |_, w, _| {
                        w.remove_window()
                    })
                    .into_any_element(),
                ),
                window,
                cx,
            );
            body = body
                .child(header)
                .when(
                    self.pending_paste.is_some() && self.terminal.is_some(),
                    |body| {
                        body.child(paste_confirmation(
                            p,
                            cx.listener(|s, _, _, cx| {
                                if let Some(text) = s.pending_paste.take() {
                                    s.paste(&text, cx);
                                }
                            }),
                            cx.listener(|s, _, _, cx| {
                                s.pending_paste = None;
                                cx.notify();
                            }),
                        ))
                    },
                )
                .child(
                    col()
                        .id("terminal-grid")
                        .relative()
                        .child(self.measure_grid(width, cx))
                        .track_focus(&self.focus)
                        .p(px(12.))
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
                        .on_scroll(cx.listener(|s, e: &ScrollEvent, _, cx| {
                            if let Some(screen) = &s.screen {
                                let mut guard = screen.lock().unwrap();
                                s.scroll_remainder -=
                                    f32::from(e.delta.pixel_delta(px(LINE)).y) / LINE;
                                let rows = s.scroll_remainder.trunc() as isize;
                                if rows != 0 && guard.scroll_viewport(rows).is_ok() {
                                    s.scroll_remainder -= rows as f32;
                                    cx.notify();
                                }
                            }
                        }))
                        .capture_key_down(cx.listener(Self::key))
                        .children(grid.as_ref().map(|grid| {
                            display::view(
                                grid,
                                [p.fg, p.bg, p.accent],
                                font,
                                font_size,
                                size(width, px(LINE)),
                            )
                        })),
                );
        } else if self.prepare.is_some() {
            let preview = self.preview.clone();
            body = body
                .child(crate::chrome::secondary_titlebar(
                    p,
                    "terminal-review-titlebar",
                    "OX Terminal",
                    None,
                    window,
                    cx,
                ))
                .child(
                    col()
                        .id("terminal-review-body")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p_4()
                        .gap_3()
                        .track_focus(&self.focus)
                        .child(div().text_size(p.text(Step::Title)).child("Review command"))
                        .child(small(p, self.project.display().to_string()))
                        .child(
                            div()
                                .bg(rgb(p.panel))
                                .p_3()
                                .font_family(FONT)
                                .child(self.preview.clone()),
                        )
                        .children(self.status.clone())
                        .child(
                            row()
                                .gap_2()
                                .child(button(
                                    p,
                                    "terminal-run",
                                    "Run",
                                    true,
                                    self.prepare.is_some(),
                                    cx.listener(|s, _, w, cx| s.run(w, cx)),
                                ))
                                .child(button(
                                    p,
                                    "terminal-copy",
                                    "Copy command",
                                    false,
                                    true,
                                    move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            preview.clone(),
                                        ))
                                    },
                                ))
                                .child(button(
                                    p,
                                    "terminal-cancel",
                                    "Cancel",
                                    false,
                                    true,
                                    |_, w, _| w.remove_window(),
                                )),
                        ),
                );
        } else {
            body = body.child(crate::chrome::secondary_titlebar(
                p,
                "terminal-error-titlebar",
                self.status
                    .clone()
                    .unwrap_or_else(|| "Terminal closed".into()),
                Some(
                    button(p, "terminal-close", "Close", false, true, |_, w, _| {
                        w.remove_window()
                    })
                    .into_any_element(),
                ),
                window,
                cx,
            ));
        }
        body
    }
}

fn paste_confirmation(
    p: Palette,
    confirm: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cancel: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    row()
        .px_3()
        .py_1()
        .gap_2()
        .child(small(p, "Pasting multiple lines may run commands."))
        .child(button(
            p,
            "terminal-confirm-paste",
            "Paste",
            true,
            true,
            confirm,
        ))
        .child(button(
            p,
            "terminal-cancel-paste",
            "Cancel",
            false,
            true,
            cancel,
        ))
}
