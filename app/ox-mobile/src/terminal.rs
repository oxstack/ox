//! A live shell or reviewed native session on the paired host.
use crate::{
    arcade::{self, Palette, Tone},
    remote,
};
use gpui::{
    Bounds, ClipboardItem, Context, ElementInputHandler, EntityInputHandler, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Pixels, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    TextInputAction, TextInputConfiguration, UTF16Selection, Window, canvas, div,
    prelude::FluentBuilder, px, relative, rgb, size,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _,
    button::{Button, ButtonVariants as _},
};
use ox_desk_core::host_protocol::Scope;
use ox_host_web::{
    client::{Operator, PairedClient},
    terminal_protocol::{
        CLIPBOARD_ANSWER_TIME, ClientTheme, Event, Grid, Input, MAX_COLS, MAX_ROWS, MIN_COLS,
        MIN_ROWS, OpenTerminal, TerminalKey, TerminalNotice, TerminalSession,
        normalize_keyboard_text,
    },
};
use std::{io, ops::Range, path::PathBuf, sync::Arc};

use crate::terminal_grid_view as display;
#[path = "../../common/terminal_input.rs"]
mod input;

#[path = "../../common/terminal_theme.rs"]
mod theme;

fn client_theme(palette: Palette) -> ClientTheme {
    theme::terminal_theme(
        [
            palette.fg,
            palette.nav,
            palette.accent,
            palette.error,
            palette.success,
            palette.warning,
            palette.muted,
        ],
        palette.light,
    )
}

#[cfg(target_os = "ios")]
thread_local! {
    static HARDWARE_SHORTCUTS: std::cell::RefCell<Option<FocusHandle>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(target_os = "ios")]
#[unsafe(no_mangle)]
extern "C" fn ox_mobile_terminal_shortcuts_active() -> bool {
    HARDWARE_SHORTCUTS.with(|focus| focus.borrow().is_some())
}

fn clear_keyboard_focus(focus: &FocusHandle) {
    #[cfg(target_os = "android")]
    crate::android_ime::clear_terminal_focus(focus);
    #[cfg(target_os = "ios")]
    HARDWARE_SHORTCUTS.with(|current| {
        let mut current = current.borrow_mut();
        if current.as_ref() == Some(focus) {
            *current = None;
        }
    });
}

const TERMINAL_KEYS: [(&str, &str, &str, &str); 6] = [
    ("terminal-tab", "Tab", "Tab", "tab"),
    ("terminal-escape", "Esc", "Escape", "escape"),
    ("terminal-up", "↑", "Up arrow", "up"),
    ("terminal-down", "↓", "Down arrow", "down"),
    ("terminal-left", "←", "Left arrow", "left"),
    ("terminal-right", "→", "Right arrow", "right"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Connecting,
    Choosing,
    Review,
    Starting,
    Running,
    Exited(Option<i32>),
    Failed,
    Closed,
}

#[derive(Clone)]
struct Review {
    command: String,
    cwd: PathBuf,
    cancels_turn: bool,
}

/// One terminal on the paired host, bound to the selected target.
///
/// Dropping this view detaches from the host-owned PTY.
pub(crate) struct Terminal {
    client: PairedClient,
    request: OpenTerminal,
    session: Option<String>,
    available: Vec<TerminalSession>,
    context: String,
    focus: FocusHandle,
    copied_command: Option<Review>,
    show_extended_keys: bool,
    sticky_control: bool,
    sticky_alt: bool,
    pending_paste: Option<(String, bool)>,
    clipboard_request: Option<u64>,
    /// Clears `clipboard_request` when the host stops accepting its answer.
    /// Replacing it cancels the timer of an earlier request or connection.
    clipboard_expiry: Option<Task<()>>,
    allow_clipboard_reads: bool,
    theme: Option<ClientTheme>,
    focused: bool,
    visible: bool,
    program_title: Option<String>,
    notice: Option<String>,
    operator: Option<Arc<Operator>>,
    phase: Phase,
    review: Option<Review>,
    grid: Option<Grid>,
    grid_sequence: u64,
    display: display::Display,
    show_display_controls: bool,
    copy_feedback: Option<Task<()>>,
    error: Option<String>,
    size: Option<(u16, u16)>,
    scroll_remainder: f32,
    pinch_remainder: f32,
    #[cfg(target_os = "android")]
    _pinch: Option<Task<()>>,
    opening: Option<Task<()>>,
    pump: Option<Task<()>>,
    _blur: Subscription,
}

impl Terminal {
    pub(crate) fn new_session(
        client: PairedClient,
        scope: Scope,
        thread: String,
        initial_command: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let context = format!("{} · {}", scope.project.display(), scope.route.label());
        let copied_command = initial_command.map(|command| Review {
            command,
            cwd: scope.project.clone(),
            cancels_turn: false,
        });
        let request = OpenTerminal::NativeSession { scope, thread };
        Self::with_request(client, request, context, copied_command, window, cx)
    }

    pub(crate) fn reviewed_approval(
        client: PairedClient,
        request: OpenTerminal,
        host: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_request(client, request, host, None, window, cx)
    }

    pub(crate) fn new_project(
        client: PairedClient,
        project: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let context = project.display().to_string();
        Self::with_request(
            client,
            OpenTerminal::Shell { project },
            context,
            None,
            window,
            cx,
        )
    }

    pub(crate) fn new_host(
        client: PairedClient,
        host: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_request(client, OpenTerminal::HostShell, host, None, window, cx)
    }

    fn with_request(
        client: PairedClient,
        request: OpenTerminal,
        context: String,
        copied_command: Option<Review>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        let blur = cx.on_focus_out(&focus, window, |terminal, _, _, cx| {
            clear_keyboard_focus(&terminal.focus);
            gpui_mobile::hide_keyboard();
            cx.notify();
        });
        #[cfg(target_os = "android")]
        let pinch = Some(Self::watch_pinch(&focus, window, cx));
        let mut terminal = Self {
            client,
            request,
            session: None,
            available: Vec::new(),
            context,
            focus,
            copied_command,
            show_extended_keys: false,
            sticky_control: false,
            sticky_alt: false,
            pending_paste: None,
            clipboard_request: None,
            clipboard_expiry: None,
            allow_clipboard_reads: false,
            theme: None,
            focused: false,
            visible: true,
            program_title: None,
            notice: None,
            operator: None,
            phase: Phase::Connecting,
            review: None,
            grid: None,
            grid_sequence: 0,
            display: display::Display::default(),
            show_display_controls: false,
            copy_feedback: None,
            error: None,
            size: None,
            scroll_remainder: 0.,
            pinch_remainder: 0.,
            #[cfg(target_os = "android")]
            _pinch: pinch,
            opening: None,
            pump: None,
            _blur: blur,
        };
        let choose = !matches!(terminal.request, OpenTerminal::ReviewedApproval { .. });
        terminal.open(None, choose, window, cx);
        terminal
    }

    #[cfg(target_os = "android")]
    fn watch_pinch(focus: &FocusHandle, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        let deltas = crate::android_ime::watch_terminal_pinch(focus.clone());
        cx.spawn_in(window, async move |terminal, cx| {
            while let Ok(delta) = deltas.recv_async().await {
                if terminal
                    .update_in(cx, |s, _, cx| s.pinch_zoom(delta, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
    }

    pub(crate) fn set_visible(
        &mut self,
        visible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        #[cfg(target_os = "android")]
        if visible {
            self._pinch = Some(Self::watch_pinch(&self.focus, window, cx));
        } else {
            self._pinch = None;
            crate::android_ime::clear_terminal_pinch(&self.focus);
        }
        if !visible {
            self.blur_keyboard(window, cx);
            if self.focused {
                self.operate(Input::Focus { focused: false });
                self.focused = false;
            }
        }
        cx.notify();
    }

    fn blur_keyboard(&self, window: &mut Window, cx: &mut Context<Self>) {
        clear_keyboard_focus(&self.focus);
        if self.focus.is_focused(window) {
            crate::mobile::Mobile::dismiss_keyboard(window, cx);
        }
    }

    fn focus_keyboard(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        if self.focus.is_focused(window) {
            #[cfg(target_os = "android")]
            crate::android_ime::set_terminal_focus(&self.focus);
            #[cfg(target_os = "ios")]
            HARDWARE_SHORTCUTS.with(|focus| *focus.borrow_mut() = Some(self.focus.clone()));
        }
    }

    #[cfg(feature = "paired-terminal-smoke")]
    pub(crate) fn smoke_grid(&self) -> Option<&Grid> {
        self.grid.as_ref()
    }

    #[cfg(feature = "paired-terminal-smoke")]
    pub(crate) fn smoke_outcome(&self) -> Option<Result<(), String>> {
        match self.phase {
            Phase::Exited(Some(0)) => Some(Ok(())),
            Phase::Exited(status) => Some(Err(format!("terminal exited with {status:?}"))),
            Phase::Closed | Phase::Failed => Some(Err(self
                .error
                .clone()
                .unwrap_or_else(|| self.status().0.to_string()))),
            _ => None,
        }
    }

    pub(crate) fn title(&self) -> &'static str {
        match self.request {
            OpenTerminal::NativeSession { .. } => "Session terminal",
            OpenTerminal::HostShell => "Host terminal",
            _ => "Project terminal",
        }
    }

    fn open(
        &mut self,
        session: Option<String>,
        choose: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let request = session.map_or_else(
            || self.request.clone(),
            |session| OpenTerminal::Attach { session },
        );
        self.open_target(request, choose, window, cx);
    }

    /// Open the requested terminal without changing this screen's default target.
    fn open_target(
        &mut self,
        request: OpenTerminal,
        choose: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.opening = None;
        self.pump = None;
        self.session = match &request {
            OpenTerminal::Attach { session } => Some(session.clone()),
            _ => None,
        };
        self.available.clear();
        self.operator = None;
        self.review = None;
        self.grid = None;
        self.grid_sequence = 0;
        self.show_extended_keys = false;
        self.sticky_control = false;
        self.sticky_alt = false;
        self.pending_paste = None;
        self.clipboard_request = None;
        self.clipboard_expiry = None;
        self.allow_clipboard_reads = false;
        self.program_title = None;
        self.notice = None;
        self.focused = false;
        self.display = display::Display::default();
        self.show_display_controls = false;
        self.copy_feedback = None;
        self.error = None;
        self.phase = Phase::Connecting;
        self.size = None;
        self.scroll_remainder = 0.;
        let client = self.client.clone();
        let executor = cx.background_executor().clone();
        let authentication = crate::device_auth::Protection::Terminal
            .required()
            .then(|| crate::device_auth::authenticate(crate::device_auth::Reason::OpenTerminal));
        let theme = client_theme(Palette::get(cx));
        self.theme = Some(theme);
        self.opening = Some(cx.spawn_in(window, async move |this, cx| {
            if let Some(authentication) = authentication {
                use crate::device_auth::Outcome;

                let result = authentication.await;
                if !matches!(result, Outcome::Allowed) {
                    let _ = this.update_in(cx, |terminal, _, cx| {
                        terminal.phase = Phase::Closed;
                        terminal.error = result.error().map(str::to_owned);
                        cx.notify();
                    });
                    return;
                }
            }
            if choose {
                let listing_client = client.clone();
                let target = request.clone();
                let available = executor
                    .spawn(async move {
                        ox_host_web::client::runtime()?
                            .block_on(listing_client.list_terminals())
                            .map(|sessions| {
                                sessions
                                    .into_iter()
                                    .filter(|session| {
                                        matches!(target, OpenTerminal::HostShell)
                                            || session.matches(&target)
                                    })
                                    .collect::<Vec<_>>()
                            })
                    })
                    .await;
                if let Ok(available) = available
                    && !available.is_empty()
                {
                    let _ = this.update_in(cx, |terminal, _, cx| {
                        terminal.available = available;
                        terminal.phase = Phase::Choosing;
                        cx.notify();
                    });
                    return;
                }
            }
            let result = executor
                .spawn(async move { remote::operator(client, request, theme) })
                .await;
            let _ = this.update_in(cx, |terminal, window, cx| {
                terminal.attach(result, window, cx)
            });
        }));
        cx.notify();
    }

    fn attach(
        &mut self,
        result: io::Result<Operator>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let operator = match result {
            Ok(operator) => Arc::new(operator),
            Err(error) => {
                self.error = Some(error.to_string());
                self.phase = Phase::Failed;
                cx.notify();
                return;
            }
        };
        self.operator = Some(operator.clone());
        self.phase = Phase::Connecting;
        self.pump = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                let Some(event) = operator.next().await else {
                    let _ = this.update_in(cx, |terminal, window, cx| terminal.ended(window, cx));
                    break;
                };
                if this
                    .update_in(cx, |terminal, window, cx| {
                        terminal.observe(event, window, cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn observe(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Review {
                review,
                cwd,
                cancels_turn,
            } => {
                self.review = Some(Review {
                    command: review,
                    cwd,
                    cancels_turn,
                });
                self.phase = Phase::Review;
            }
            Event::Running { running: true } => {
                self.review = None;
                self.phase = Phase::Running;
                if self.visible {
                    self.focus_keyboard(window, cx);
                    if matches!(self.request, OpenTerminal::ReviewedApproval { .. }) {
                        gpui_mobile::show_keyboard();
                    }
                }
            }
            Event::Running { running: false } => {}
            Event::Viewport(viewport) => {
                self.grid_sequence = viewport.sequence;
                self.grid = Some(viewport.grid);
            }
            Event::Error { error } => {
                self.pending_paste = None;
                self.error = Some(error);
                self.session = None;
                self.operator = None;
                self.phase = Phase::Failed;
                self.blur_keyboard(window, cx);
            }
            Event::Exit { exit } => {
                self.session = None;
                self.pending_paste = None;
                self.operator = None;
                self.phase = Phase::Exited(exit);
                self.blur_keyboard(window, cx);
            }
            Event::Session { session } => {
                self.session = Some(session.id);
                self.program_title = session.title;
            }
            Event::Notice { notice } => self.notice(notice, window, cx),
            Event::Sessions { .. } | Event::Closed { .. } | Event::Unknown(_) => {}
        }
        cx.notify();
    }

    fn notice(&mut self, notice: TerminalNotice, window: &Window, cx: &mut Context<Self>) {
        match notice {
            TerminalNotice::Bell => arcade::haptics::trigger(arcade::haptics::Haptic::Light),
            TerminalNotice::CopyUnavailable => {
                self.notice =
                    Some("The command output could not be copied from this selection.".into())
            }
            TerminalNotice::Title { title } => {
                self.program_title = (!title.is_empty()).then_some(title)
            }
            TerminalNotice::CommandOutput { text } | TerminalNotice::ClipboardWrite { text } => {
                cx.write_to_clipboard(ClipboardItem::new_string(text))
            }
            TerminalNotice::ClipboardRead { id } => {
                self.clipboard_request = Some(id);
                self.expire_clipboard_request(id, cx);
                if self.allow_clipboard_reads
                    && self.focus.is_focused(window)
                    && window.is_window_active()
                {
                    self.clipboard_reply(true, cx);
                }
            }
            TerminalNotice::SearchResult { found } => {
                self.notice = (!found).then(|| "No match in scrollback.".to_owned());
            }
            TerminalNotice::Notification { title, body } => {
                self.notice = Some(if title.is_empty() {
                    body
                } else {
                    format!("{title} · {body}")
                });
            }
        }
    }

    fn operate(&mut self, input: Input) -> bool {
        self.send_input(|operator| operator.operate(input))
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
            self.operate(reply);
        }
        cx.notify();
    }

    /// The host closed the socket without an exit or error frame.
    fn ended(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.operator = None;
        self.pending_paste = None;
        self.clipboard_request = None;
        self.clipboard_expiry = None;
        self.blur_keyboard(window, cx);
        if !matches!(self.phase, Phase::Exited(_) | Phase::Failed) {
            self.phase = Phase::Closed;
        }
        cx.notify();
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        if self.phase != Phase::Review {
            return;
        }
        let Some(operator) = self.operator.clone() else {
            return;
        };
        match operator.run() {
            Ok(()) => {
                self.error = None;
                self.review = None;
                self.phase = Phase::Starting;
            }
            Err(error) => {
                self.error = Some(error.to_string());
                self.review = None;
                self.phase = Phase::Failed;
            }
        }
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.platform && event.keystroke.key == "f" {
            self.show_display_controls = true;
            self.display.toggle_search(window, cx);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if display::Display::copy_shortcut(event) {
            self.copy_selection(cx);
            cx.stop_propagation();
            return;
        }
        if let Some(delta) = display::Display::zoom_shortcut(event) {
            self.display.zoom(delta);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        match input::key(event, false, self.sticky_control, self.sticky_alt) {
            input::Input::Paste => self.paste_clipboard(cx),
            input::Input::Key(key) => {
                self.send_key(key);
            }
            input::Input::Copy | input::Input::Ignore => return,
        }
        cx.notify();
        cx.stop_propagation();
    }

    fn send_key(&mut self, mut key: TerminalKey) {
        key.control |= self.sticky_control;
        key.alt |= self.sticky_alt;
        if self.send_input(|operator| operator.key(key)) {
            self.sticky_control = false;
            self.sticky_alt = false;
        }
    }

    fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = input::clipboard(cx) {
            self.paste(text, false, cx);
        }
    }

    fn paste(&mut self, text: String, from_review: bool, cx: &mut Context<Self>) {
        if self.phase != Phase::Running || self.operator.is_none() {
            return;
        }
        if input::confirm_paste(
            crate::preferences::confirm_multiline_terminal_paste(),
            self.grid
                .as_ref()
                .is_some_and(|grid| grid.presentation.bracketed_paste),
            &text,
        ) {
            self.pending_paste = Some((text, from_review));
        } else {
            self.pending_paste = None;
            self.send_paste(&text, from_review);
        }
        cx.notify();
    }

    fn send_paste(&mut self, text: &str, from_review: bool) {
        if self.send_input(|operator| operator.paste(text)) && from_review {
            self.copied_command = None;
        }
    }

    fn commit_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if text.is_empty() {
            return;
        }
        if self.sticky_control || self.sticky_alt {
            let special = match text {
                "\r" | "\n" | "\r\n" => Some("enter"),
                "\t" => Some("tab"),
                "\x08" | "\x7f" => Some("backspace"),
                _ => None,
            };
            if let Some(name) = special {
                self.send_key(TerminalKey {
                    name: name.into(),
                    ..Default::default()
                });
                cx.notify();
                return;
            }
            if text.chars().count() == 1 && !text.starts_with(char::is_control) {
                self.send_key(TerminalKey {
                    name: text.to_lowercase(),
                    text: Some(text.into()),
                    shift: text.starts_with(char::is_uppercase),
                    ..Default::default()
                });
                cx.notify();
                return;
            }
        }
        if self.send_keys(&normalize_keyboard_text(text)) {
            self.sticky_control = false;
            self.sticky_alt = false;
        }
        cx.notify();
    }

    fn pinch_zoom(&mut self, delta: f32, cx: &mut Context<Self>) {
        if delta == 0. {
            self.pinch_remainder = 0.;
            return;
        }
        if self.phase != Phase::Running || !delta.is_finite() {
            return;
        }
        let step = 1.1f32.ln();
        self.pinch_remainder += delta;
        let zoom = (self.pinch_remainder / step).trunc().clamp(-4., 4.) as i8;
        if zoom != 0 {
            self.display.zoom(zoom);
            self.pinch_remainder -= f32::from(zoom) * step;
            cx.notify();
        }
    }

    fn screen(
        &mut self,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let font_size = self.display.font_size(theme.mono_font_size);
        let font = self.display.mobile_font(cx);
        let line = font_size * 1.35;
        let width = display::cell_advance(window, &font, font_size);
        let this = cx.entity().downgrade();
        let current_size = self.size;
        #[cfg(target_os = "android")]
        let pinch_focus = self.focus.clone();
        let running = self.phase == Phase::Running;

        arcade::mono_well(palette, cx)
            .id("terminal-screen")
            .relative()
            .flex_1()
            .min_h_0()
            .gap_0()
            .line_height(line)
            .overflow_hidden()
            .overflow_x_scroll()
            .role(gpui::Role::Terminal)
            .aria_label("Terminal screen")
            .on_pinch(cx.listener(|terminal, event: &gpui::PinchEvent, _, cx| {
                let delta = if event.phase == gpui::TouchPhase::Moved {
                    event.delta
                } else {
                    0.
                };
                terminal.pinch_zoom(delta, cx);
                cx.stop_propagation();
            }))
            .on_scroll(
                cx.listener(move |terminal, event: &gpui::ScrollEvent, _, cx| {
                    let Some(operator) = terminal
                        .operator
                        .as_ref()
                        .filter(|_| terminal.phase == Phase::Running)
                    else {
                        return;
                    };
                    let delta = f32::from(event.delta.pixel_delta(line).y);
                    if delta == 0. {
                        return;
                    }
                    terminal.scroll_remainder -= delta / f32::from(line);
                    let rows = (terminal.scroll_remainder as i16)
                        .clamp(-(MAX_ROWS as i16), MAX_ROWS as i16);
                    if rows != 0 && operator.scroll(rows).is_ok() {
                        terminal.scroll_remainder -= f32::from(rows);
                        terminal.display.clear_selection();
                        cx.notify();
                    }
                    cx.stop_propagation();
                }),
            )
            .child(
                canvas(
                    move |bounds, window, cx| {
                        #[cfg(target_os = "android")]
                        crate::android_ime::set_terminal_pinch_area(
                            &pinch_focus,
                            if running { bounds } else { Default::default() },
                            window.scale_factor(),
                        );
                        if !running {
                            return;
                        }
                        // The well has 12pt horizontal, 8pt vertical padding and a 1pt border.
                        let rows =
                            (f32::from(bounds.size.height - px(18.)) / f32::from(line)) as u16;
                        let cols =
                            (f32::from(bounds.size.width - px(26.)) / f32::from(width)) as u16;
                        let desired = (
                            rows.clamp(MIN_ROWS, MAX_ROWS),
                            cols.clamp(MIN_COLS, MAX_COLS),
                        );
                        if current_size == Some(desired) {
                            return;
                        }
                        let this = this.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = this.update(cx, |terminal, _| {
                                if terminal.size != Some(desired)
                                    && terminal.phase == Phase::Running
                                    && terminal.operator.as_ref().is_some_and(|operator| {
                                        operator.resize(desired.0, desired.1).is_ok()
                                    })
                                {
                                    terminal.size = Some(desired);
                                }
                            });
                        });
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .children(self.grid.as_ref().map(|grid| {
                self.display.view(
                    grid,
                    [palette.fg, palette.nav, palette.accent],
                    font,
                    font_size,
                    size(width, line),
                    palette.motion,
                    cx,
                )
            }))
    }

    fn copy_selection(&mut self, cx: &mut Context<Self>) {
        if !self.display.copy(self.grid.as_ref(), cx) {
            return;
        }
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        let timer = cx
            .background_executor()
            .timer(std::time::Duration::from_secs(2));
        self.copy_feedback = Some(cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |terminal, cx| {
                terminal.copy_feedback = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn display_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let can_copy = self
            .grid
            .as_ref()
            .is_some_and(|grid| self.display.selected_text(grid).is_some());
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        button(
                            "terminal-display-options",
                            if self.show_display_controls {
                                "Close display options"
                            } else {
                                "Display options"
                            },
                        )
                        .on_click(cx.listener(
                            |terminal, _, window, cx| {
                                terminal.show_display_controls = !terminal.show_display_controls;
                                if !terminal.show_display_controls {
                                    let editing = terminal.display.search_open()
                                        || terminal.display.font_field().is_some();
                                    if terminal.display.search_open() {
                                        terminal.display.toggle_search(window, cx);
                                    }
                                    if terminal.display.font_field().is_some() {
                                        terminal.display.toggle_font_field(window, cx);
                                    }
                                    if editing {
                                        crate::mobile::Mobile::dismiss_keyboard(window, cx);
                                    }
                                }
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        button(
                            "terminal-copy-selection",
                            if self.copy_feedback.is_some() {
                                "Copied ✓"
                            } else {
                                "Copy selection"
                            },
                        )
                        .min_w(px(130.))
                        .disabled(!can_copy)
                        .on_click(cx.listener(|terminal, _, _, cx| terminal.copy_selection(cx))),
                    ),
            )
            .when(self.show_display_controls, |view| {
                view.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .child(
                            button(
                                "terminal-find",
                                if self.display.search_open() {
                                    "Close find"
                                } else {
                                    "Find"
                                },
                            )
                            .on_click(cx.listener(
                                |terminal, _, window, cx| {
                                    terminal.display.toggle_search(window, cx);
                                    if terminal.display.search_open() {
                                        gpui_mobile::show_keyboard();
                                    } else {
                                        crate::mobile::Mobile::dismiss_keyboard(window, cx);
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                        .when(self.session.is_some(), |controls| {
                            controls.child(button("terminal-new-here", "New shell here").on_click(
                                cx.listener(|terminal, _, window, cx| {
                                    if let Some(session) = terminal.session.clone() {
                                        terminal.open_target(
                                            OpenTerminal::ShellFrom { session },
                                            false,
                                            window,
                                            cx,
                                        );
                                    }
                                }),
                            ))
                        })
                        .child(
                            button(
                                "terminal-font",
                                if self.display.font_field().is_some() {
                                    "Cancel font"
                                } else {
                                    "Font"
                                },
                            )
                            .on_click(cx.listener(
                                |terminal, _, window, cx| {
                                    terminal.display.toggle_font_field(window, cx);
                                    if terminal.display.font_field().is_some() {
                                        gpui_mobile::show_keyboard();
                                    } else {
                                        crate::mobile::Mobile::dismiss_keyboard(window, cx);
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                        .children(
                            [
                                ("terminal-prev-prompt", "Previous prompt", true),
                                ("terminal-next-prompt", "Next prompt", false),
                            ]
                            .map(|(id, label, backwards)| {
                                button(id, label).on_click(cx.listener(
                                    move |terminal, _, _, cx| {
                                        terminal.operate(Input::JumpPrompt { backwards });
                                        cx.notify();
                                    },
                                ))
                            }),
                        )
                        .child(
                            button("terminal-copy-command-output", "Copy command output")
                                .disabled(!can_copy)
                                .on_click(cx.listener(|terminal, _, _, cx| {
                                    if let Some(position) = terminal.display.selection_origin() {
                                        terminal.operate(Input::CopyCommandOutput {
                                            sequence: terminal.grid_sequence,
                                            row: position.row as u16,
                                            column: position.column as u16,
                                        });
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(button("terminal-select-all", "Select viewport").on_click(
                            cx.listener(|terminal, _, _, cx| {
                                if let Some(grid) = &terminal.grid {
                                    terminal.display.select_all(grid);
                                    cx.notify();
                                }
                            }),
                        ))
                        .children(
                            [
                                ("terminal-zoom-out", "Zoom out", -1),
                                ("terminal-zoom-reset", "Reset zoom", 0),
                                ("terminal-zoom-in", "Zoom in", 1),
                            ]
                            .map(|(id, label, delta)| {
                                button(id, label).on_click(cx.listener(
                                    move |terminal, _, _, cx| {
                                        terminal.display.zoom(delta);
                                        cx.notify();
                                    },
                                ))
                            }),
                        ),
                )
                .children(self.display.search_field().map(|field| {
                    div().flex().flex_wrap().gap_1().child(field).children(
                        [
                            ("terminal-prev-match", "Previous match", true),
                            ("terminal-next-match", "Next match", false),
                        ]
                        .map(|(id, label, backwards)| {
                            button(id, label).on_click(cx.listener(move |terminal, _, _, cx| {
                                if let Some(query) = terminal.display.query(cx) {
                                    terminal.operate(Input::Find {
                                        query: query.to_string(),
                                        backwards,
                                    });
                                    cx.notify();
                                }
                            }))
                        }),
                    )
                }))
                .when_some(self.display.font_field(), |view, field| {
                    view.child(field)
                        .child(
                            button("terminal-apply-font", "Apply font").on_click(cx.listener(
                                |terminal, _, window, cx| {
                                    terminal.display.apply_font(cx);
                                    crate::mobile::Mobile::dismiss_keyboard(window, cx);
                                    cx.notify();
                                },
                            )),
                        )
                })
            })
    }

    fn send_keys(&mut self, keys: &str) -> bool {
        self.send_input(|operator| operator.keys(keys))
    }

    fn send_input(&mut self, send: impl FnOnce(&Operator) -> io::Result<()>) -> bool {
        if self.phase != Phase::Running {
            return false;
        }
        let Some(operator) = &self.operator else {
            return false;
        };
        self.error = send(operator).err().map(|error| error.to_string());
        if self.error.is_none() {
            self.display.clear_selection();
            self.scroll_remainder = 0.;
        }
        self.error.is_none()
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(operator) = &self.operator
            && matches!(self.phase, Phase::Running | Phase::Starting)
        {
            self.error = operator.close().err().map(|error| error.to_string());
            cx.notify();
            return;
        }
        window.blur(cx);
        self.opening = None;
        self.pump = None;
        self.operator = None;
        self.review = None;
        self.pending_paste = None;
        self.phase = Phase::Closed;
        cx.notify();
    }

    fn reconnect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open(self.session.clone(), self.session.is_none(), window, cx);
    }

    fn status(&self) -> (SharedString, bool) {
        match self.phase {
            Phase::Choosing => (
                "Choose a running terminal or start a new one.".into(),
                false,
            ),
            Phase::Connecting => ("Verifying terminal access…".into(), false),
            Phase::Review => ("Review before running.".into(), false),
            Phase::Starting => ("Starting…".into(), false),
            Phase::Running => ("Connected".into(), false),
            Phase::Exited(Some(code)) => {
                (format!("Process exited with status {code}.").into(), false)
            }
            Phase::Exited(None) => ("Process exited.".into(), false),
            Phase::Failed => ("The terminal could not start.".into(), true),
            Phase::Closed => ("Terminal disconnected.".into(), true),
        }
    }

    fn session_picker(&self, palette: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .id("terminal-sessions")
            .overflow_y_scroll()
            .children(self.available.iter().enumerate().map(|(index, session)| {
                let id = session.id.clone();
                arcade::tappable_card(("resume-terminal", index), palette, false)
                    .child(format!(
                        "Terminal {} · {}",
                        index + 1,
                        session.cwd.display()
                    ))
                    .on_click(cx.listener(move |terminal, _, window, cx| {
                        terminal.open(Some(id.clone()), false, window, cx);
                    }))
            }))
            .child(button("new-terminal", "New terminal").on_click(
                cx.listener(|terminal, _, window, cx| terminal.open(None, false, window, cx)),
            ))
    }

    fn copied_command_review(
        &self,
        command: Review,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.review_card(command, cx)
            .max_h(relative(0.35))
            .id("terminal-copied-command")
            .overflow_y_scroll()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        arcade::primary_keycap(
                            button("terminal-insert-copy", "Insert copied command"),
                            palette,
                        )
                        .on_click(cx.listener(|terminal, _, _, cx| {
                            if let Some(review) = terminal.copied_command.clone() {
                                terminal.paste(review.command, true, cx);
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        button("terminal-discard-copy", "Discard copy").on_click(cx.listener(
                            |terminal, _, _, cx| {
                                terminal.copied_command = None;
                                cx.notify();
                            },
                        )),
                    ),
            )
    }

    fn keyboard_controls(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(target_os = "ios")]
        let keyboard_visible = gpui_mobile::keyboard_height() > 0.0;
        #[cfg(target_os = "android")]
        let keyboard_visible = crate::android_ime::visible();
        let input_focus = self.focus.clone();
        let input_target = cx.entity();
        let dismiss = keyboard_visible && self.focus.is_focused(window);
        div()
            .flex()
            .items_center()
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::key))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window, cx| {
                        window.handle_input(
                            &input_focus,
                            ElementInputHandler::new(bounds, input_target),
                            cx,
                        );
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(
                button(
                    "terminal-keyboard",
                    if dismiss { "Hide keyboard" } else { "Keyboard" },
                )
                .ghost()
                .on_click(cx.listener(move |terminal, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    if dismiss {
                        crate::mobile::Mobile::dismiss_keyboard(window, cx);
                    } else {
                        terminal.focus_keyboard(window, cx);
                        gpui_mobile::show_keyboard();
                    }
                    cx.notify();
                })),
            )
    }

    fn review_card(&self, review: Review, cx: &mut Context<Self>) -> gpui::Div {
        let palette = Palette::get(cx);
        arcade::card(palette)
            .child(arcade::eyebrow(
                palette,
                Tone::Warning,
                "REVIEW COMMAND",
                cx,
            ))
            .child(div().text_sm().child(self.context.clone()))
            .child(
                arcade::mono_well(palette, cx)
                    .child(arcade::eyebrow(
                        palette,
                        Tone::Muted,
                        "WORKING DIRECTORY",
                        cx,
                    ))
                    .child(review.cwd.display().to_string())
                    .child(arcade::eyebrow(palette, Tone::Accent, "COMMAND", cx))
                    .child(review.command),
            )
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        #[cfg(target_os = "android")]
        crate::android_ime::clear_terminal_pinch(&self.focus);
        clear_keyboard_focus(&self.focus);
    }
}

fn button(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id)
        .label(label)
        .min_h(px(arcade::TOUCH_TARGET))
        .flex_shrink_0()
}

// The native keyboard keeps marked text in its own composition buffer. The
// terminal only receives commits, with no local copy of its input or history.
const ANDROID_SURROUNDING_TEXT: usize = 128;

impl EntityInputHandler for Terminal {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        // Android computes surrounding-deletion ranges against this query.
        // Place placeholders around the caret so it can count Backspace and
        // Delete without exposing PTY input.
        (cfg!(target_os = "android") && range == (0..usize::MAX))
            .then(|| " ".repeat(ANDROID_SURROUNDING_TEXT * 2))
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let caret = if cfg!(target_os = "android") {
            ANDROID_SURROUNDING_TEXT
        } else {
            0
        };
        Some(UTF16Selection {
            range: caret..caret,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        None
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {}

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        _: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cfg!(target_os = "android") && text.is_empty() {
            if let Some(range) = range {
                let backspaces = ANDROID_SURROUNDING_TEXT.saturating_sub(range.start);
                let deletes = range
                    .end
                    .saturating_sub(ANDROID_SURROUNDING_TEXT)
                    .min(ANDROID_SURROUNDING_TEXT);
                let mut events = Vec::with_capacity(3);
                for (name, mut presses) in [("backspace", backspaces), ("delete", deletes)] {
                    if presses == 0 {
                        continue;
                    }
                    if events.is_empty() && (self.sticky_control || self.sticky_alt) {
                        events.push(TerminalKey {
                            name: name.into(),
                            control: self.sticky_control,
                            alt: self.sticky_alt,
                            ..Default::default()
                        });
                        presses -= 1;
                    }
                    if presses != 0 {
                        events.push(TerminalKey {
                            name: name.into(),
                            additional_presses: (presses - 1) as u8,
                            ..Default::default()
                        });
                    }
                }
                if !events.is_empty()
                    && self.send_input(|operator| operator.operate(Input::KeySequence { events }))
                {
                    self.sticky_control = false;
                    self.sticky_alt = false;
                }
                cx.notify();
            }
        } else {
            self.commit_text(text, cx);
        }
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(bounds)
    }

    fn character_index_for_point(
        &mut self,
        _: gpui::Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }

    fn text_input_configuration(
        &mut self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> TextInputConfiguration {
        TextInputConfiguration {
            autocorrect: false,
            suggestions: false,
            input_action: TextInputAction::Enter,
            ..Default::default()
        }
    }
}

impl Render for Terminal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        if self.phase == Phase::Running {
            let theme = client_theme(palette);
            if self.theme != Some(theme) && self.operate(Input::Theme { theme }) {
                self.theme = Some(theme);
            }
            let focused = self.focus.is_focused(window) && window.is_window_active();
            if self.focused != focused && self.operate(Input::Focus { focused }) {
                self.focused = focused;
                if focused {
                    self.size = None;
                }
            }
        }
        let (status, danger) = self.status();
        let running = self.phase == Phase::Running;
        let ended = matches!(self.phase, Phase::Exited(_) | Phase::Failed | Phase::Closed);
        let reconnect = ended && !matches!(self.request, OpenTerminal::ReviewedApproval { .. });
        let active = !ended && self.phase != Phase::Choosing;
        let review = self.review.clone().filter(|_| self.phase == Phase::Review);
        let reviewing = review.is_some();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_2()
            .when(!reviewing, |view| {
                view.child(
                    arcade::card(palette)
                        .gap_2()
                        .when(running, |card| card.flex_row().items_center())
                        .child(
                            div()
                                .when(running, |context| context.flex_1())
                                .min_w_0()
                                .truncate()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .text_color(rgb(palette.muted))
                                .child(
                                    self.program_title.as_ref().unwrap_or(&self.context).clone(),
                                ),
                        )
                        .child(
                            div()
                                .id("terminal-status")
                                .text_sm()
                                .role(gpui::Role::Status)
                                .text_color(rgb(if danger { palette.error } else { palette.muted }))
                                .child(status),
                        )
                        .when(running, |card| {
                            card.child(
                                button("terminal-paste", "Paste")
                                    .min_h(px(arcade::TOUCH_TARGET))
                                    .flex_shrink_0()
                                    .on_click(cx.listener(|terminal, _, _, cx| {
                                        terminal.paste_clipboard(cx);
                                    })),
                            )
                        }),
                )
            })
            .when(self.phase == Phase::Choosing, |view| {
                view.child(self.session_picker(palette, cx))
            })
            .when_some(self.error.clone(), |view, error| {
                view.child(
                    arcade::banner(palette, Tone::Error, "ERROR", error, cx).child(
                        div().flex().items_center().pr(px(8.)).child(
                            button("dismiss-terminal-error", "Dismiss")
                                .ghost()
                                .on_click(cx.listener(|view, _, _, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    view.error = None;
                                    cx.notify();
                                })),
                        ),
                    ),
                )
            })
            .when_some(self.notice.clone(), |view, notice| {
                view.child(arcade::banner_dismiss(
                    palette,
                    Tone::Accent,
                    "NOTICE",
                    notice,
                    "dismiss-terminal-notice",
                    cx.listener(|view, _, _, cx| {
                        view.notice = None;
                        cx.notify();
                    }),
                    cx,
                ))
            })
            .when(running && self.clipboard_request.is_some(), |view| {
                view.child(
                    arcade::card(palette)
                        .child("Clipboard contents may include passwords. Allow this terminal to read them?")
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    arcade::primary_keycap(
                                        button("terminal-allow-clipboard", "Allow once").min_h(px(48.)),
                                        palette,
                                    )
                                    .on_click(
                                        cx.listener(|s, _, _, cx| s.clipboard_reply(true, cx)),
                                    ),
                                )
                                .child(button("terminal-trust-clipboard", "Allow for this connection").on_click(
                                    cx.listener(|s, _, _, cx| {
                                        s.allow_clipboard_reads = true;
                                        s.clipboard_reply(true, cx);
                                    }),
                                ))
                                .child(button("terminal-deny-clipboard", "Deny").on_click(
                                    cx.listener(|s, _, _, cx| s.clipboard_reply(false, cx)),
                                )),
                        ),
                )
            })
            .when(running && self.allow_clipboard_reads, |view| {
                view.child(button("terminal-revoke-clipboard", "Ask before clipboard reads").on_click(
                    cx.listener(|s, _, _, cx| {
                        s.allow_clipboard_reads = false;
                        cx.notify();
                    }),
                ))
            })
            .when(running && self.pending_paste.is_some(), |view| {
                view.child(
                    arcade::card(palette)
                        .child("Pasting multiple lines may run commands.")
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    arcade::primary_keycap(
                                        button("terminal-confirm-paste", "Paste").min_h(px(48.)),
                                        palette,
                                    )
                                    .on_click(cx.listener(
                                        |terminal, _, _, cx| {
                                            if let Some((text, from_review)) =
                                                terminal.pending_paste.take()
                                            {
                                                terminal.send_paste(&text, from_review);
                                            }
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(button("terminal-cancel-paste", "Cancel").on_click(
                                    cx.listener(|terminal, _, _, cx| {
                                        terminal.pending_paste = None;
                                        cx.notify();
                                    }),
                                )),
                        ),
                )
            })
            .when_some(review, |view, review| {
                view.child(
                    self.review_card(review, cx)
                        .id("terminal-review")
                        .max_h(relative(0.75))
                        .overflow_y_scroll(),
                )
            })
            .when(!reviewing && self.phase != Phase::Choosing, |view| {
                view.child(self.screen(palette, window, cx))
                    .when_some(
                        self.copied_command
                            .clone()
                            .filter(|_| running && self.pending_paste.is_none()),
                        |view, command| {
                            view.child(self.copied_command_review(command, palette, cx))
                        },
                    )
                    .when(running, |view| {
                        view.child(self.keyboard_controls(window, cx))
                    })
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when(self.grid.is_some(), |view| {
                        view.child(self.display_controls(cx))
                    })
                    .when(running, |view| {
                        view.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_1()
                                .children(TERMINAL_KEYS.map(|(id, label, accessible, keys)| {
                                    button(id, label)
                                        .min_w(px(arcade::TOUCH_TARGET))
                                        .accessibility_label(accessible)
                                        .on_click(cx.listener(move |terminal, _, _, cx| {
                                            arcade::haptics::trigger(
                                                arcade::haptics::Haptic::Light,
                                            );
                                            terminal.send_key(TerminalKey {
                                                name: keys.into(),
                                                ..Default::default()
                                            });
                                            cx.notify();
                                        }))
                                }))
                                .child(
                                    button(
                                        "terminal-control",
                                        if self.sticky_control {
                                            "Ctrl ✓"
                                        } else {
                                            "Ctrl"
                                        },
                                    )
                                    .min_w(px(arcade::TOUCH_TARGET))
                                    .accessibility_label(if self.sticky_control {
                                        "Control on for next key"
                                    } else {
                                        "Control off"
                                    })
                                    .on_click(cx.listener(
                                        |terminal, _, _, cx| {
                                            terminal.sticky_control = !terminal.sticky_control;
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    button(
                                        "terminal-alt",
                                        if self.sticky_alt { "Alt ✓" } else { "Alt" },
                                    )
                                    .min_w(px(arcade::TOUCH_TARGET))
                                    .accessibility_label(if self.sticky_alt {
                                        "Alt on for next key"
                                    } else {
                                        "Alt off"
                                    })
                                    .on_click(cx.listener(
                                        |terminal, _, _, cx| {
                                            terminal.sticky_alt = !terminal.sticky_alt;
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    button(
                                        "terminal-more-keys",
                                        if self.show_extended_keys {
                                            "Fewer keys"
                                        } else {
                                            "More keys"
                                        },
                                    )
                                    .on_click(cx.listener(
                                        |terminal, _, _, cx| {
                                            terminal.show_extended_keys =
                                                !terminal.show_extended_keys;
                                            cx.notify();
                                        },
                                    )),
                                )
                                .flex_shrink_0(),
                        )
                    })
                    .when(running && self.show_extended_keys, |view| {
                        view.child(
                            div().flex().flex_wrap().gap_1().children(
                                [
                                    ("home", "Home"),
                                    ("end", "End"),
                                    ("pageup", "PgUp"),
                                    ("pagedown", "PgDn"),
                                    ("insert", "Ins"),
                                    ("delete", "Del"),
                                    ("f1", "F1"),
                                    ("f2", "F2"),
                                    ("f3", "F3"),
                                    ("f4", "F4"),
                                    ("f5", "F5"),
                                    ("f6", "F6"),
                                    ("f7", "F7"),
                                    ("f8", "F8"),
                                    ("f9", "F9"),
                                    ("f10", "F10"),
                                    ("f11", "F11"),
                                    ("f12", "F12"),
                                ]
                                .map(|(key, label)| {
                                    button(SharedString::from(format!("terminal-key-{key}")), label)
                                        .min_w(px(arcade::TOUCH_TARGET))
                                        .on_click(cx.listener(move |terminal, _, _, cx| {
                                            terminal.send_key(TerminalKey {
                                                name: key.into(),
                                                ..Default::default()
                                            });
                                            cx.notify();
                                        }))
                                }),
                            ),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap(px(2.))
                            .when(reviewing, |row| {
                                row.child(
                                    arcade::primary_keycap(
                                        button("terminal-run", if self.review.as_ref().is_some_and(|review| review.cancels_turn) { "Cancel turn and run" } else { "Run" }),
                                        palette,
                                    )
                                        .on_click(cx.listener(|terminal, _, _, cx| {
                                            arcade::haptics::trigger(
                                                arcade::haptics::Haptic::Medium,
                                            );
                                            terminal.run(cx);
                                        })),
                                )
                            })
                            .when(running, |row| {
                                row.child(
                                    button("terminal-interrupt", "Ctrl+C")
                                        .danger()
                                        .accessibility_label("Interrupt, Control C")
                                        .on_click(cx.listener(|terminal, _, _, cx| {
                                            arcade::haptics::trigger(
                                                arcade::haptics::Haptic::Warning,
                                            );
                                            terminal.send_input(|operator| {
                                                operator.key(TerminalKey {
                                                    name: "c".into(),
                                                    control: true,
                                                    ..Default::default()
                                                })
                                            });
                                            cx.notify();
                                        })),
                                )
                            })
                            .when(active, |row| {
                                row.child(
                                    button(
                                        "terminal-disconnect",
                                        if running || self.phase == Phase::Starting {
                                            "Close terminal"
                                        } else {
                                            "Cancel"
                                        },
                                    )
                                    .accessibility_label("End the terminal process")
                                    .on_click(cx.listener(
                                        |terminal, _, window, cx| {
                                            arcade::haptics::trigger(
                                                arcade::haptics::Haptic::Warning,
                                            );
                                            terminal.close(window, cx);
                                        },
                                    )),
                                )
                            })
                            .when(reconnect, |row| {
                                row.child(
                                    arcade::primary_keycap(
                                        button("terminal-reconnect", "Reconnect"),
                                        palette,
                                    )
                                    .accessibility_label("Reconnect to the host terminal")
                                    .on_click(cx.listener(
                                        |terminal, _, window, cx| {
                                            arcade::haptics::trigger(
                                                arcade::haptics::Haptic::Medium,
                                            );
                                            terminal.reconnect(window, cx);
                                        },
                                    )),
                                )
                            })
                            .flex_shrink_0(),
                    )
                    .max_h(relative(0.60))
                    .id("terminal-controls")
                    .overflow_y_scroll()
                    .flex_shrink_0(),
            )
    }
}
