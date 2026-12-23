//! The same signed PTY review and screen stream used by paired phones.
use super::{
    DisplayAction, client_theme, display, input, measure_terminal, paste_confirmation,
    terminal_font, terminal_metrics, terminal_shortcut, terminal_toolbar,
};
use crate::{
    appearance::Palette,
    kit::{button, col, danger_button, small},
    platform::hosts::SavedHost,
};
use gpui::{prelude::*, *};
use ox_host_web::{
    client,
    terminal_protocol::{
        CLIPBOARD_ANSWER_TIME, ClientTheme, Event, Grid, Input, MAX_COLS, MAX_ROWS, MIN_COLS,
        MIN_ROWS, OpenTerminal, Pointer, TerminalNotice,
    },
};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone)]
enum Host {
    Local,
    Paired(SavedHost),
}

impl Host {
    async fn terminal(self, request: OpenTerminal) -> io::Result<Channels> {
        self.terminal_with_theme(request, None).await
    }

    async fn terminal_with_theme(
        self,
        request: OpenTerminal,
        theme: Option<ClientTheme>,
    ) -> io::Result<Channels> {
        match self {
            Self::Paired(host) => host.client()?.terminal_with_theme(request, theme).await,
            Self::Local => {
                let paths = ox_host_service::Paths::discover()?;
                ox_host_service::ensure_running(&paths)?;
                client::local_terminal_with_theme(&paths.state_dir, request, theme).await
            }
        }
    }
}

type Channels = (flume::Sender<Input>, flume::Receiver<Event>);

#[path = "workspace.rs"]
mod workspace;
pub(crate) use workspace::{Workspace, open, open_local};

pub(crate) fn inline(
    host: SavedHost,
    request: OpenTerminal,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Panel> {
    cx.new(|cx| Panel::new(Host::Paired(host), request, false, true, window, cx))
}

/// A shell opened in a conversation. Text sent to it waits at the prompt for
/// the user's Enter.
pub(crate) fn inline_shell(
    host: Option<SavedHost>,
    project: std::path::PathBuf,
    insert: Option<String>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Panel> {
    let host = host.map_or(Host::Local, Host::Paired);
    cx.new(|cx| {
        let mut panel = Panel::new(
            host,
            OpenTerminal::Shell { project },
            false,
            true,
            window,
            cx,
        );
        panel.focus_on_start = true;
        panel.insert = insert.and_then(|text| super::prompt_text(&text));
        panel
    })
}

/// How long a shell gets to announce bracketed paste before text is typed as is.
const PROMPT_WAIT: std::time::Duration = std::time::Duration::from_millis(1200);

pub(crate) struct Panel {
    inline: bool,
    /// Take the keyboard when the process starts without a review step.
    focus_on_start: bool,
    /// Text to place at the prompt once the shell can take it.
    insert: Option<String>,
    insert_deadline: Option<Task<()>>,
    /// Set once the user ends the shell, even before it has connected.
    closing: Arc<AtomicBool>,
    focus: FocusHandle,
    session: Option<String>,
    finished: bool,
    split: bool,
    managed: bool,
    input: Option<flume::Sender<Input>>,
    /// Kept on `Panel` so dropping/detaching cancels the event loop and closes
    /// the host channel immediately instead of leaking on an idle shell.
    connection: Option<Task<()>>,
    preview: Option<String>,
    cancels_turn: bool,
    running: bool,
    grid: Option<Grid>,
    grid_sequence: u64,
    display: display::Display,
    scroll_remainder: f32,
    status: String,
    size: Option<(u16, u16)>,
    pending_paste: Option<String>,
    clipboard_request: Option<u64>,
    /// Clears `clipboard_request` when the host stops accepting its answer.
    /// Replacing it cancels the timer of an earlier request or connection.
    clipboard_expiry: Option<Task<()>>,
    allow_clipboard_reads: bool,
    theme: Option<ClientTheme>,
    focused: Option<bool>,
    reporting_focus: Option<Task<()>>,
    title: Option<String>,
    pointer: Pointer,
}
impl Panel {
    fn new(
        host: Host,
        request: OpenTerminal,
        managed: bool,
        inline: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let session = match &request {
            OpenTerminal::Attach { session } => Some(session.clone()),
            _ => None,
        };
        let mut panel = Self {
            inline,
            focus_on_start: false,
            insert: None,
            insert_deadline: None,
            closing: Arc::default(),
            focus: cx.focus_handle(),
            input: None,
            connection: None,
            session,
            finished: false,
            preview: None,
            cancels_turn: false,
            running: false,
            grid: None,
            grid_sequence: 0,
            display: display::Display::default(),
            scroll_remainder: 0.,
            status: "Connecting…".into(),
            size: None,
            pending_paste: None,
            clipboard_request: None,
            clipboard_expiry: None,
            allow_clipboard_reads: false,
            theme: None,
            focused: None,
            reporting_focus: None,
            title: None,
            pointer: Default::default(),
            split: false,
            managed,
        };
        panel.connect(host, request, window, cx);
        panel
    }

    pub(crate) fn is_running(&self) -> bool {
        self.running
    }

    pub(crate) fn inline_focus(&self) -> Option<FocusHandle> {
        self.is_running().then(|| self.focus.clone())
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.finished
    }

    /// End the host's process. A project shell otherwise outlives this view.
    pub(crate) fn end(&mut self) {
        self.closing.store(true, Ordering::Release);
        self.send(Input::Close);
    }

    /// Place text at the prompt of this shell without running it.
    pub(crate) fn insert(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = super::prompt_text(text) else {
            return;
        };
        self.insert = Some(text);
        self.pending_paste = None;
        self.flush_insert(self.running && self.insert_deadline.is_none(), cx);
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// A shell that reports bracketed paste holds the text at its prompt. One
    /// that never does gets a single line typed as is, and is asked before
    /// several lines, which it would run.
    fn flush_insert(&mut self, waited: bool, cx: &mut Context<Self>) {
        if !self.running || self.insert.is_none() {
            return;
        }
        let bracketed = self
            .grid
            .as_ref()
            .is_some_and(|grid| grid.presentation.bracketed_paste);
        if !bracketed && !waited {
            return;
        }
        let Some(text) = self.insert.take() else {
            return;
        };
        self.insert_deadline = None;
        let confirm = cx
            .global::<crate::preferences::behavior::Active>()
            .0
            .terminal_confirm_multiline_paste;
        if input::confirm_paste(confirm, bracketed, &text) {
            self.pending_paste = Some(text);
            cx.notify();
        } else {
            self.paste(text, cx);
        }
    }

    fn connect(
        &mut self,
        host: Host,
        request: OpenTerminal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let theme = client_theme(Palette::get(cx));
        self.theme = Some(theme);
        let closing = self.closing.clone();
        let closing_bg = closing.clone();
        let task = cx.background_spawn(async move {
            let result =
                client::runtime()?.block_on(host.terminal_with_theme(request, Some(theme)));
            // If `end()` was called and the panel dropped before connect returned,
            // still close the host process before dropping the channel.
            if closing_bg.load(Ordering::Acquire)
                && let Ok((ref input, _)) = result
            {
                let _ = input.try_send(Input::Close);
            }
            result
        });
        self.connection = Some(cx.spawn_in(window, async move |this, cx| {
            let (input, events) = match task.await {
                Ok(pair) => pair,
                Err(e) => {
                    let _ = this.update_in(cx, |s, _, cx| {
                        s.status = e.to_string();
                        s.finished = true;
                        cx.notify()
                    });
                    return;
                }
            };
            let closer = input.clone();
            let attached = this
                .update_in(cx, |s, _, _| {
                    s.input = Some(input);
                })
                .is_ok();
            // A shell closed while it was connecting still ends on the host.
            if closing.load(Ordering::Acquire) {
                let _ = closer.try_send(Input::Close);
            }
            // Release the local clone so `Panel::input` is the sole sender; dropping
            // `Panel` then closes the input channel even while the shell is idle.
            drop(closer);
            if !attached {
                return;
            }
            let mut finished = false;
            while let Ok(first) = events.recv_async().await {
                // Drain queued events in one UI-thread turn and coalesce consecutive
                // Viewport frames so output bursts render once with the latest grid.
                let mut batch = vec![first];
                for _ in 0..256 {
                    let Ok(next) = events.try_recv() else {
                        break;
                    };
                    if matches!(next, Event::Viewport(_))
                        && matches!(batch.last(), Some(Event::Viewport(_)))
                    {
                        *batch.last_mut().expect("non-empty batch") = next;
                    } else {
                        batch.push(next);
                    }
                }
                let mut end = false;
                if this
                    .update_in(cx, |s, window, cx| {
                        let mut changed = false;
                        for v in batch {
                            if matches!(v, Event::Exit { .. } | Event::Error { .. }) {
                                end = true;
                            }
                            match v {
                                Event::Session { session } => {
                                    s.session = Some(session.id);
                                    s.title = session.title;
                                    changed = true;
                                }
                                Event::Notice { notice } => {
                                    s.notice(notice, window, cx);
                                    changed = true;
                                }
                                Event::Sessions { .. }
                                | Event::Closed { .. }
                                | Event::Unknown(_) => {}
                                Event::Review {
                                    review,
                                    cwd,
                                    cancels_turn,
                                } => {
                                    s.preview = Some(review);
                                    s.cancels_turn = cancels_turn;
                                    s.status = format!("Run on host · {}", cwd.display());
                                    changed = true;
                                }
                                Event::Running { running } => {
                                    s.running = running;
                                    if running {
                                        s.preview = None;
                                        s.cancels_turn = false;
                                        // Focus waits for the next draw, which a
                                        // conversation the user has left skips.
                                        cx.notify();
                                        let wait = cx.background_executor().timer(PROMPT_WAIT);
                                        s.insert_deadline =
                                            Some(cx.spawn(async move |this, cx| {
                                                wait.await;
                                                let _ = this.update(cx, |s, cx| {
                                                    s.insert_deadline = None;
                                                    s.flush_insert(true, cx);
                                                });
                                            }));
                                    }
                                    s.status.clear();
                                    s.report_focus(
                                        s.focus.is_focused(window) && window.is_window_active(),
                                        cx,
                                    );
                                    changed = true;
                                }
                                Event::Viewport(viewport) => {
                                    s.grid_sequence = viewport.sequence;
                                    s.grid = Some(viewport.grid);
                                    s.flush_insert(false, cx);
                                    changed = true;
                                }
                                Event::Error { error } => {
                                    s.status = error;
                                    changed = true;
                                }
                                Event::Exit { exit } => {
                                    s.status = exit.map_or_else(
                                        || "Terminal closed".into(),
                                        |n| format!("Exited with status {n}"),
                                    );
                                    changed = true;
                                }
                            }
                            if end {
                                break;
                            }
                        }
                        if changed {
                            cx.notify();
                        }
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
            let _ = this.update_in(cx, |s, _, cx| {
                if !finished {
                    s.status = "Host terminal disconnected".into();
                }
                s.running = false;
                s.finished = true;
                s.preview = None;
                s.input = None;
                s.pending_paste = None;
                cx.notify()
            });
        }));
    }
    fn notice(&mut self, notice: TerminalNotice, window: &Window, cx: &mut Context<Self>) {
        let focused = self.focus.is_focused(window) && window.is_window_active();
        match notice {
            TerminalNotice::Bell => self.status = "Terminal bell".into(),
            TerminalNotice::CopyUnavailable => {
                self.status = "The command output could not be copied from this selection.".into()
            }
            TerminalNotice::Title { title } => self.title = (!title.is_empty()).then_some(title),
            TerminalNotice::CommandOutput { text } => {
                cx.write_to_clipboard(ClipboardItem::new_string(text))
            }
            TerminalNotice::ClipboardWrite { text } if focused => {
                cx.write_to_clipboard(ClipboardItem::new_string(text))
            }
            TerminalNotice::ClipboardRead { id } if focused => {
                self.clipboard_request = Some(id);
                self.expire_clipboard_request(id, cx);
                if self.allow_clipboard_reads {
                    self.clipboard_reply(true, cx);
                }
            }
            TerminalNotice::ClipboardWrite { .. } | TerminalNotice::ClipboardRead { .. } => {}
            // Desktop does not ask for replacements.
            TerminalNotice::Replaced { .. } => {}
            TerminalNotice::SearchResult { found } => {
                self.status = if found {
                    String::new()
                } else {
                    "No match in scrollback.".into()
                };
            }
            TerminalNotice::Notification { title, body } => {
                self.status = if title.is_empty() {
                    body
                } else {
                    format!("{title} · {body}")
                };
            }
        }
    }

    fn display_action(
        &mut self,
        action: DisplayAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(action, DisplayAction::Paste) {
            self.focus.focus(window, cx);
            self.paste_clipboard(cx);
            return;
        }
        let input = match action {
            DisplayAction::FindMatch(backwards) => {
                self.display.query(cx).map(|query| Input::Find {
                    query: query.to_string(),
                    backwards,
                })
            }
            DisplayAction::Prompt(backwards) => Some(Input::JumpPrompt { backwards }),
            DisplayAction::CopyOutput => {
                self.display
                    .selection_origin()
                    .map(|position| Input::CopyCommandOutput {
                        sequence: self.grid_sequence,
                        row: position.row as u16,
                        column: position.column as u16,
                    })
            }
            _ => None,
        };
        if let Some(input) = input {
            self.send(input);
        }
        action.apply(&mut self.display, &self.focus, window, cx);
    }

    /// Drops the consent prompt once the host no longer accepts its answer.
    fn expire_clipboard_request(&mut self, id: u64, cx: &mut Context<Self>) {
        let timer = cx.background_executor().timer(CLIPBOARD_ANSWER_TIME);
        self.clipboard_expiry = Some(cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |terminal, cx| {
                if terminal.clipboard_request == Some(id) {
                    terminal.clipboard_request = None;
                    cx.notify();
                }
            });
        }));
    }

    fn clipboard_reply(&mut self, allow: bool, cx: &mut Context<Self>) {
        if let Some(id) = self.clipboard_request.take() {
            let text = allow.then(|| input::clipboard(cx)).flatten();
            let mut reply = Input::ClipboardReply { id, text };
            if !reply.fits_frame() {
                reply = Input::ClipboardReply { id, text: None };
            }
            self.send(reply);
        }
        cx.notify();
    }

    fn report_focus(&mut self, focused: bool, cx: &mut Context<Self>) {
        if !self.running || self.focused == Some(focused) {
            return;
        }
        let Some(input) = self.input.clone() else {
            return;
        };
        self.focused = Some(focused);
        self.reporting_focus = Some(cx.background_spawn(async move {
            let _ = input.send_async(Input::Focus { focused }).await;
        }));
    }

    fn send(&mut self, frame: Input) -> bool {
        self.input
            .as_ref()
            .is_some_and(|tx| tx.try_send(frame).is_ok())
    }
    fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        if !self.running {
            return;
        }
        let Some(text) = input::clipboard(cx) else {
            return;
        };
        let behavior = cx.global::<crate::preferences::behavior::Active>().0;
        let bracketed = self
            .grid
            .as_ref()
            .is_some_and(|grid| grid.presentation.bracketed_paste);
        if input::confirm_paste(behavior.terminal_confirm_multiline_paste, bracketed, &text) {
            self.pending_paste = Some(text);
            cx.notify();
        } else {
            self.pending_paste = None;
            self.paste(text, cx);
        }
    }

    fn paste(&mut self, text: String, cx: &mut Context<Self>) {
        if self.send(Input::Paste { text }) {
            self.scroll_remainder = 0.;
        } else {
            self.status = "Terminal input is full.".into();
        }
        cx.notify();
    }

    fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if terminal_shortcut(&mut self.display, &self.focus, e, window, cx) {
            return;
        }
        if display::Display::copy_shortcut(e) {
            self.display.copy(self.grid.as_ref(), cx);
            cx.stop_propagation();
            return;
        }
        if !self.focus.is_focused(window) {
            return;
        }
        if !self.running {
            return;
        }
        let behavior = cx.global::<crate::preferences::behavior::Active>().0;
        let frame = match input::key(e, behavior.terminal_option_as_alt, false, false) {
            input::Input::Paste => {
                self.paste_clipboard(cx);
                cx.stop_propagation();
                return;
            }
            input::Input::Key(event) if event.fits_frame() => Input::Key { event },
            _ => return,
        };
        if self.send(frame) {
            self.scroll_remainder = 0.;
        } else {
            self.status = "Terminal input is full.".into();
            cx.notify();
        }
        self.display.clear_selection();
        cx.stop_propagation();
    }
}
impl Render for Panel {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_on_start && self.running {
            self.focus_on_start = false;
            let focus = self.focus.clone();
            w.defer(cx, move |window, cx| focus.focus(window, cx));
        }
        let probe = || {
            serde_json::json!({
                "reviewing": self.preview.is_some(),
                "running": self.running,
                "exited": self.finished,
                "status": self.status,
            })
        };
        if self.inline {
            crate::platform::layout_probe::embedded_state(w, "inline_terminal", probe);
        } else {
            crate::platform::layout_probe::begin_frame(w, "OX Terminal", probe);
        }
        let p = Palette::get(cx);
        if self.running {
            let theme = client_theme(p);
            if self.theme != Some(theme) && self.send(Input::Theme { theme }) {
                self.theme = Some(theme);
            }
            let focused = self.focus.is_focused(w) && w.is_window_active();
            if self.focused != Some(focused) {
                self.report_focus(focused, cx);
                if focused {
                    self.size = None;
                }
            }
        }
        let this = cx.entity().downgrade();
        self.display.set_pointer(
            self.grid
                .as_ref()
                .filter(|grid| grid.presentation.mouse_tracking)
                .map(|_| {
                    let callback: display::PointerHandler = std::rc::Rc::new(move |pointer, cx| {
                        let _ = this.update(cx, |panel, _| {
                            panel.pointer = pointer;
                            panel.send(Input::Mouse { pointer });
                        });
                    });
                    callback
                }),
        );
        let mut content = col()
            .flex_1()
            .min_h_0()
            .p_3()
            .gap_2()
            .capture_key_down(cx.listener(|s, event: &KeyDownEvent, w, cx| {
                if !s.display.search_open() {
                    return;
                }
                if event.keystroke.key == "escape" {
                    terminal_shortcut(&mut s.display, &s.focus, event, w, cx);
                } else if event.keystroke.key == "enter" {
                    s.display_action(
                        DisplayAction::FindMatch(event.keystroke.modifiers.shift),
                        w,
                        cx,
                    );
                    cx.stop_propagation();
                }
            }));
        if !self.status.is_empty() {
            content = content.child(crate::kit::banner_tone_dismiss(
                p,
                "remote-terminal-status",
                "remote-terminal-status-dismiss",
                p.accent,
                self.status.clone(),
                cx.listener(|s, _, _, cx| {
                    s.status.clear();
                    cx.notify();
                }),
            ));
        }
        if let Some(preview) = self.preview.clone() {
            content = content
                .child(
                    div()
                        .bg(rgb(p.panel))
                        .p_3()
                        .font_family(terminal_font(&self.display, cx).family)
                        .child(preview),
                )
                .child(button(
                    p,
                    "start-remote-terminal",
                    if self.cancels_turn {
                        "Cancel turn and run"
                    } else {
                        "Run"
                    },
                    true,
                    true,
                    cx.listener(|s, _, w, cx| {
                        if s.preview.is_some() && s.send(Input::Run) {
                            s.preview = None;
                            s.status = "Starting…".into();
                        }
                        s.focus.focus(w, cx);
                        cx.notify()
                    }),
                ));
        }
        let close = (self.managed && self.running).then(|| {
            danger_button(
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
            )
            .into_any_element()
        });
        if !self.managed
            && let Some(title) = &self.title
        {
            content = content.child(small(p, title.clone()));
        }
        if self.clipboard_request.is_some() {
            content = content.child(
                col()
                    .gap_1()
                    .child("Clipboard contents may include passwords. Allow this terminal to read them?")
                    .child(crate::kit::row().gap_2().children(
                        [("Allow once", true, false), ("Allow for this connection", true, true), ("Deny", false, false)]
                            .map(|(label, allow, remember)| {
                                button(
                                    p, label, label, allow && !remember, true,
                                    cx.listener(move |s, _, _, cx| {
                                        s.allow_clipboard_reads = remember;
                                        s.clipboard_reply(allow, cx);
                                    }),
                                )
                            }),
                    )),
            );
        }
        if self.running && self.allow_clipboard_reads {
            content = content.child(button(
                p,
                "terminal-revoke-clipboard",
                "Ask before clipboard reads",
                false,
                true,
                cx.listener(|s, _, _, cx| {
                    s.allow_clipboard_reads = false;
                    cx.notify();
                }),
            ));
        }
        if self.running && self.pending_paste.is_some() {
            content = content.child(paste_confirmation(
                p,
                cx.listener(|panel, _, _, cx| {
                    if let Some(text) = panel.pending_paste.take() {
                        panel.paste(text, cx);
                    }
                }),
                cx.listener(|panel, _, _, cx| {
                    panel.pending_paste = None;
                    cx.notify();
                }),
            ));
        }
        let (font, font_size, cells) = terminal_metrics(&self.display, p, w, cx);
        if self.grid.is_some() {
            let entity = cx.entity();
            content = content.child(terminal_toolbar(
                p,
                &self.display,
                self.running,
                close,
                move |action, w, cx| {
                    entity.update(cx, |s, cx| s.display_action(action, w, cx));
                },
            ));
        } else if let Some(close) = close {
            content = content.child(crate::kit::row().child(close));
        }
        let resize = cx.entity().downgrade();
        col().size_full().child(
            content.child(
                col()
                    .id("remote-terminal-grid")
                    .role(Role::Terminal)
                    .aria_label("Terminal screen")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .track_focus(&self.focus)
                    .capture_key_down(cx.listener(Self::key))
                    .child(measure_terminal(
                        cells,
                        px(0.),
                        move |(rows, cols), _, cx| {
                            let _ = resize.update(cx, |s, _| {
                                let rows = rows.clamp(MIN_ROWS, MAX_ROWS);
                                let cols = cols.clamp(MIN_COLS, MAX_COLS);
                                if s.running
                                    && s.size != Some((rows, cols))
                                    && s.send(Input::Resize { rows, cols })
                                {
                                    s.size = Some((rows, cols));
                                }
                            });
                        },
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _, w, cx| s.focus.focus(w, cx)),
                    )
                    .on_scroll(cx.listener(move |s, e: &ScrollEvent, _, cx| {
                        if !s.running {
                            return;
                        }
                        s.scroll_remainder -= f32::from(e.delta.pixel_delta(cells.height).y)
                            / f32::from(cells.height);
                        let rows =
                            (s.scroll_remainder as i16).clamp(-(MAX_ROWS as i16), MAX_ROWS as i16);
                        if rows != 0
                            && s.send(Input::ScrollAt {
                                rows,
                                pointer: s.pointer,
                            })
                        {
                            s.scroll_remainder -= f32::from(rows);
                            s.display.clear_selection();
                            cx.notify();
                        }
                    }))
                    .children(self.grid.as_ref().map(|grid| {
                        self.display.view(
                            grid,
                            [p.fg, p.bg, p.accent],
                            font,
                            font_size,
                            cells,
                            p.motion,
                            cx,
                        )
                    })),
            ),
        )
    }
}
