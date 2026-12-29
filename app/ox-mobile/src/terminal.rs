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
    ActiveTheme as _, Disableable as _, Selectable as _,
    button::{Button, ButtonVariants as _},
};
use ox_desk_core::host_protocol::Scope;
use ox_host_web::{
    client::{Operator, PairedClient},
    terminal_protocol::{
        CLIPBOARD_ANSWER_TIME, ClientTheme, Event, Grid, Input, MAX_COLS, MAX_ROWS, MIN_COLS,
        MIN_ROWS, OpenTerminal, TerminalKey, TerminalNotice, TerminalSession,
        normalize_keyboard_text, prompt_text,
    },
};
use std::{
    io,
    ops::Range,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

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
struct IosTerminalFocus {
    focus: FocusHandle,
    software_keyboard: bool,
}

#[cfg(target_os = "ios")]
thread_local! {
    static HARDWARE_SHORTCUTS: std::cell::RefCell<Option<IosTerminalFocus>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(target_os = "ios")]
#[unsafe(no_mangle)]
extern "C" fn ox_mobile_terminal_shortcuts_active() -> bool {
    HARDWARE_SHORTCUTS.with(|focus| focus.borrow().is_some())
}

#[cfg(target_os = "ios")]
#[unsafe(no_mangle)]
extern "C" fn ox_mobile_terminal_software_keyboard_active() -> bool {
    HARDWARE_SHORTCUTS.with(|focus| {
        focus
            .borrow()
            .as_ref()
            .is_some_and(|state| state.software_keyboard)
    })
}

fn set_keyboard_focus(focus: &FocusHandle, software_keyboard: Option<bool>) {
    #[cfg(target_os = "android")]
    {
        let _ = software_keyboard;
        crate::android_ime::set_terminal_focus(focus);
    }
    #[cfg(target_os = "ios")]
    HARDWARE_SHORTCUTS.with(|current| {
        let mut current = current.borrow_mut();
        let keep = current
            .as_ref()
            .filter(|state| &state.focus == focus)
            .map(|state| state.software_keyboard)
            .unwrap_or(false);
        *current = Some(IosTerminalFocus {
            focus: focus.clone(),
            software_keyboard: software_keyboard.unwrap_or(keep),
        });
    });
}

fn clear_keyboard_focus(focus: &FocusHandle) {
    #[cfg(target_os = "android")]
    crate::android_ime::clear_terminal_focus(focus);
    #[cfg(target_os = "ios")]
    HARDWARE_SHORTCUTS.with(|current| {
        let mut current = current.borrow_mut();
        if current.as_ref().is_some_and(|state| &state.focus == focus) {
            *current = None;
        }
    });
}

#[path = "../../common/terminal_keys.rs"]
mod soft_keys;

use soft_keys::{Action, SoftKey};

/// Used for the key panel until the system keyboard has reported its height.
const DEFAULT_PANEL_HEIGHT: f32 = 260.;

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
    /// The extended key panel takes the system keyboard's place.
    key_panel: bool,
    /// The last height of the system keyboard, for the key panel.
    keyboard_height: Option<Pixels>,
    keyboard_was_visible: bool,
    menu_open: bool,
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
    /// Shows for a moment that a program copied something.
    program_copied: Option<Task<()>>,
    error: Option<String>,
    size: Option<(u16, u16)>,
    scroll_remainder: f32,
    pinch_remainder: f32,
    #[cfg(target_os = "android")]
    _pinch: Option<Task<()>>,
    opening: Option<Task<()>>,
    pump: Option<Task<()>>,
    /// Shown inside a conversation, which supplies the surrounding header.
    inline: bool,
    /// Text to place at the prompt once the shell can take it.
    insert: Option<String>,
    insert_deadline: Option<Task<()>>,
    /// Set once the user ends the shell, even before it has connected.
    closing: Arc<AtomicBool>,
    _focus: Subscription,
    _blur: Subscription,
}

/// How long a shell gets to announce bracketed paste before text is typed as is.
const PROMPT_WAIT: std::time::Duration = std::time::Duration::from_millis(1200);

/// A shell closed while it was connecting still ends on the host, also when
/// its view is already gone.
fn close_if_ended(result: &io::Result<Operator>, closing: &AtomicBool) {
    if let Ok(operator) = result
        && closing.load(Ordering::Relaxed)
    {
        let _ = operator.close();
    }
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
        let mut terminal = Self::with_request(client, request, host, None, window, cx);
        terminal.inline = true;
        terminal
    }

    /// A shell inside a conversation, in the directory its agent works in.
    /// `insert` waits at the prompt for the user's Enter.
    pub(crate) fn inline_shell(
        client: PairedClient,
        project: PathBuf,
        host: String,
        insert: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let request = OpenTerminal::Shell { project };
        let mut terminal = Self::with_request(client, request, host, None, window, cx);
        terminal.inline = true;
        terminal.insert = insert.as_deref().and_then(prompt_text);
        terminal
    }

    /// Place text at the prompt of this shell without running it.
    pub(crate) fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        let Some(text) = prompt_text(text) else {
            return;
        };
        self.insert = Some(text);
        self.pending_paste = None;
        self.flush_insert(
            self.phase == Phase::Running && self.insert_deadline.is_none(),
            cx,
        );
        cx.notify();
    }

    pub(crate) fn is_shell(&self) -> bool {
        self.request.is_shell()
    }

    /// Whether this terminal can still take a suggested command.
    pub(crate) fn is_open_shell(&self) -> bool {
        self.request.is_shell() && !self.is_ended()
    }

    /// Whether this terminal has finished or failed and no longer has a live session.
    pub(crate) fn is_ended(&self) -> bool {
        matches!(self.phase, Phase::Exited(_) | Phase::Failed | Phase::Closed)
    }

    /// End the host's process. A project shell otherwise outlives this view.
    pub(crate) fn end(&mut self) {
        self.closing.store(true, Ordering::Relaxed);
        if let Some(operator) = &self.operator {
            let _ = operator.close();
        }
    }

    /// A shell that reports bracketed paste holds the text at its prompt. One
    /// that never does gets a single line typed as is, and is asked before
    /// several lines, which it would run.
    fn flush_insert(&mut self, waited: bool, cx: &mut Context<Self>) {
        if self.phase != Phase::Running || self.insert.is_none() {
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
        if input::confirm_paste(
            crate::preferences::confirm_multiline_terminal_paste(),
            bracketed,
            &text,
        ) {
            self.pending_paste = Some((text, false));
        } else {
            self.send_paste(&text, false);
        }
        cx.notify();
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
        let focus_in = cx.on_focus_in(&focus, window, |terminal, _, cx| {
            set_keyboard_focus(&terminal.focus, None);
            cx.notify();
        });
        let blur = cx.on_focus_out(&focus, window, |terminal, _, window, cx| {
            clear_keyboard_focus(&terminal.focus);
            crate::mobile::hide_keyboard_on_blur(window, cx);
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
            key_panel: false,
            keyboard_height: None,
            keyboard_was_visible: false,
            menu_open: false,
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
            program_copied: None,
            error: None,
            size: None,
            scroll_remainder: 0.,
            pinch_remainder: 0.,
            #[cfg(target_os = "android")]
            _pinch: pinch,
            opening: None,
            pump: None,
            inline: false,
            insert: None,
            insert_deadline: None,
            closing: Arc::default(),
            _focus: focus_in,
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

    pub(crate) fn is_terminal_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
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
            set_keyboard_focus(&self.focus, None);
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

    /// The full-screen terminal shows its state and menu in the screen header.
    /// A reviewed approval runs inside the conversation and keeps its own.
    fn in_header(&self) -> bool {
        !self.inline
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
        self.key_panel = false;
        self.menu_open = false;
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
        self.program_copied = None;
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
        let closing = self.closing.clone();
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
            let result = if choose {
                // The list and the new terminal's socket and signed request
                // are fetched together. Nothing starts on the host until the
                // request is sent, which happens only when there is nothing
                // to choose from, and from a separate step: closing or
                // reopening this screen drops this task, so a terminal
                // prepared meanwhile is never opened.
                let target = request.clone();
                let (available, prepared) = match ox_host_web::client::runtime() {
                    Ok(runtime) => {
                        struct AbortOnDrop<F: FnOnce()>(Option<F>);
                        impl<F: FnOnce()> Drop for AbortOnDrop<F> {
                            fn drop(&mut self) {
                                if let Some(abort) = self.0.take() {
                                    abort();
                                }
                            }
                        }
                        let (avail_tx, avail_rx) = flume::bounded(1);
                        let (prep_tx, prep_rx) = flume::bounded(1);
                        let list_handle = runtime.spawn({
                            let client = client.clone();
                            async move {
                                let _ = avail_tx.send(client.list_terminals().await);
                            }
                        });
                        let prep_handle = runtime.spawn(async move {
                            let _ =
                                prep_tx.send(client.prepare_terminal(request, Some(theme)).await);
                        });
                        let _guard = AbortOnDrop(Some(move || {
                            list_handle.abort();
                            prep_handle.abort();
                        }));
                        let available = avail_rx.recv_async().await.unwrap_or_else(|_| {
                            Err(io::Error::other("Terminal listing cancelled"))
                        });
                        let prepared = prep_rx.recv_async().await.unwrap_or_else(|_| {
                            Err(io::Error::other("Terminal preparation cancelled"))
                        });
                        (available, prepared)
                    }
                    Err(e) => (Err(io::Error::other(e.to_string())), Err(e)),
                };
                let available = available.map(|sessions| {
                    sessions
                        .into_iter()
                        .filter(|session| {
                            matches!(target, OpenTerminal::HostShell) || session.matches(&target)
                        })
                        .collect::<Vec<_>>()
                });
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
                match prepared {
                    Ok(prepared) => {
                        executor
                            .spawn(async move {
                                let result =
                                    ox_host_web::client::runtime()?.block_on(prepared.open());
                                close_if_ended(&result, &closing);
                                result
                            })
                            .await
                    }
                    Err(e) => Err(e),
                }
            } else {
                executor
                    .spawn(async move {
                        let result = remote::operator(client, request, theme);
                        close_if_ended(&result, &closing);
                        result
                    })
                    .await
            };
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
                let Some(first) = operator.next().await else {
                    let _ = this.update_in(cx, |terminal, window, cx| terminal.ended(window, cx));
                    break;
                };
                // Drain queued events in one UI turn and coalesce consecutive
                // Viewport frames so output bursts render once with the latest grid.
                let mut batch = vec![first];
                for _ in 0..256 {
                    let Ok(next) = operator.try_next() else {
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
                if this
                    .update_in(cx, |terminal, window, cx| {
                        let mut changed = false;
                        for event in batch {
                            if terminal.observe(event, window, cx) {
                                changed = true;
                            }
                        }
                        if changed {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn observe(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) -> bool {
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
                true
            }
            Event::Running { running: true } => {
                self.review = None;
                self.phase = Phase::Running;
                if self.visible {
                    if self.inline {
                        self.show_system_keyboard(window, cx);
                    } else {
                        self.focus_keyboard(window, cx);
                    }
                }
                let wait = cx.background_executor().timer(PROMPT_WAIT);
                self.insert_deadline = Some(cx.spawn(async move |this, cx| {
                    wait.await;
                    let _ = this.update(cx, |terminal, cx| {
                        terminal.insert_deadline = None;
                        terminal.flush_insert(true, cx);
                    });
                }));
                true
            }
            Event::Running { running: false } => false,
            Event::Viewport(viewport) => {
                self.grid_sequence = viewport.sequence;
                self.grid = Some(viewport.grid);
                self.flush_insert(false, cx);
                true
            }
            Event::Error { error } => {
                self.pending_paste = None;
                self.error = Some(error);
                self.session = None;
                self.operator = None;
                self.phase = Phase::Failed;
                self.blur_keyboard(window, cx);
                true
            }
            Event::Exit { exit } => {
                self.session = None;
                self.pending_paste = None;
                self.operator = None;
                self.phase = Phase::Exited(exit);
                self.blur_keyboard(window, cx);
                true
            }
            Event::Session { session } => {
                self.session = Some(session.id);
                self.program_title = session.title;
                true
            }
            Event::Notice { notice } => {
                let bell_only = matches!(notice, TerminalNotice::Bell);
                self.notice(notice, window, cx);
                !bell_only
            }
            Event::Sessions { .. } | Event::Closed { .. } | Event::Unknown(_) => false,
        }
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
                self.program_copy(text, cx)
            }
            TerminalNotice::ClipboardRead { id } => {
                self.clipboard_request = Some(id);
                self.expire_clipboard_request(id, cx);
                if self.allow_clipboard_reads && self.in_use(window) {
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

    /// Whether the person has this terminal in front of them. Hiding the
    /// software keyboard to read the output does not change that.
    fn in_use(&self, window: &Window) -> bool {
        self.visible && window.is_window_active()
    }

    fn program_copy(&mut self, text: String, cx: &mut Context<Self>) {
        let cleared = text.is_empty();
        let copied = crate::turn_review::write_clipboard(&text);
        if !copied {
            // Clears the clipboard, or keeps text the phone refused for OX.
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        if cleared {
            return;
        }
        if !copied {
            self.notice = Some(
                "The copied text is too large for other apps. You can still paste it in OX.".into(),
            );
            return;
        }
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        let timer = cx
            .background_executor()
            .timer(std::time::Duration::from_secs(2));
        self.program_copied = Some(cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |terminal, cx| {
                terminal.program_copied = None;
                cx.notify();
            });
        }));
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
        // Back leaves the terminal; the shell must not read it as Escape.
        #[cfg(target_os = "android")]
        if event.keystroke.key == "escape" && crate::android_back::escape_is_back() {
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
        } else {
            self.notice = Some("No text to paste.".into());
            cx.notify();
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

    /// Find, font, prompt jumps and zoom, opened from the terminal menu.
    fn display_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let can_copy = self.can_copy();
        div()
            .id("terminal-display-controls")
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_1()
            .max_h(relative(0.4))
            .overflow_y_scroll()
            .when(self.show_display_controls, |view| {
                view.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .child(
                            button("terminal-display-done", "Done")
                                .accessibility_label("Close display options")
                                .on_click(cx.listener(|terminal, _, window, cx| {
                                    terminal.close_display_controls(window, cx);
                                })),
                        )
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
                                        terminal.key_panel = false;
                                        crate::mobile::show_keyboard();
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
                                        terminal.key_panel = false;
                                        crate::mobile::show_keyboard();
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
                .children(
                    self.display
                        .search_field()
                        .zip(self.display.search_focus(cx))
                        .map(|(field, focus)| {
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_1()
                                .child(crate::keyboard_on_tap(field, focus))
                                .children(
                                    [
                                        ("terminal-prev-match", "Previous match", true),
                                        ("terminal-next-match", "Next match", false),
                                    ]
                                    .map(
                                        |(id, label, backwards)| {
                                            button(id, label).on_click(cx.listener(
                                                move |terminal, _, _, cx| {
                                                    if let Some(query) = terminal.display.query(cx)
                                                    {
                                                        terminal.operate(Input::Find {
                                                            query: query.to_string(),
                                                            backwards,
                                                        });
                                                        cx.notify();
                                                    }
                                                },
                                            ))
                                        },
                                    ),
                                )
                        }),
                )
                .when_some(
                    self.display.font_field().zip(self.display.font_focus(cx)),
                    |view, (field, focus)| {
                        view.child(crate::keyboard_on_tap(field, focus)).child(
                            button("terminal-apply-font", "Apply font").on_click(cx.listener(
                                |terminal, _, window, cx| {
                                    terminal.display.apply_font(cx);
                                    crate::mobile::Mobile::dismiss_keyboard(window, cx);
                                    cx.notify();
                                },
                            )),
                        )
                    },
                )
            })
    }

    fn can_copy(&self) -> bool {
        self.grid
            .as_ref()
            .is_some_and(|grid| self.display.selected_text(grid).is_some())
    }

    fn close_display_controls(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_display_controls = false;
        let editing = self.display.search_open() || self.display.font_field().is_some();
        if self.display.search_open() {
            self.display.toggle_search(window, cx);
        }
        if self.display.font_field().is_some() {
            self.display.toggle_font_field(window, cx);
        }
        if editing {
            crate::mobile::Mobile::dismiss_keyboard(window, cx);
        }
        cx.notify();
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

    /// The system keyboard's height above the bottom safe area, while it is up.
    fn system_keyboard_height(window: &Window) -> Option<Pixels> {
        #[cfg(target_os = "ios")]
        {
            let _ = window;
            let height = gpui_mobile::keyboard_height();
            (height > 0.).then(|| px(height))
        }
        #[cfg(target_os = "android")]
        {
            let bottom = crate::android_ime::bottom_px();
            (bottom > 0).then(|| {
                let keyboard = px(bottom as f32 / window.scale_factor());
                (keyboard - window.insets().effective().bottom).max(px(0.))
            })
        }
    }

    /// Follow the system keyboard: remember its height for the key panel, and
    /// give it the panel's place when it comes back up.
    fn observe_keyboard(&mut self, window: &Window) -> bool {
        let height = Self::system_keyboard_height(window);
        if let Some(height) = height {
            self.keyboard_height = Some(height);
            if self.key_panel && !self.keyboard_was_visible {
                self.key_panel = false;
            }
        } else if self.keyboard_was_visible && self.focus.is_focused(window) {
            set_keyboard_focus(&self.focus, Some(false));
        }
        self.keyboard_was_visible = height.is_some();
        height.is_some()
    }

    fn panel_height(&self, window: &Window) -> Pixels {
        let most = f32::from(window.viewport_size().height) * 0.5;
        let height = self
            .keyboard_height
            .map_or(DEFAULT_PANEL_HEIGHT, f32::from)
            .clamp(180., most.max(180.));
        px(height)
    }

    fn show_system_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.key_panel = false;
        self.focus.focus(window, cx);
        if self.focus.is_focused(window) {
            set_keyboard_focus(&self.focus, Some(true));
        }
        crate::mobile::show_keyboard();
        cx.notify();
    }

    /// Swap the system keyboard for the key panel, or back. The terminal keeps
    /// focus, so a hardware keyboard still types into it.
    fn toggle_key_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        if self.key_panel {
            self.show_system_keyboard(window, cx);
            return;
        }
        self.key_panel = true;
        self.focus.focus(window, cx);
        if self.focus.is_focused(window) {
            set_keyboard_focus(&self.focus, Some(false));
        }
        crate::mobile::hide_keyboard_now();
        cx.notify();
    }

    fn toggle_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        let keyboard_up =
            Self::system_keyboard_height(window).is_some() && self.focus.is_focused(window);
        if keyboard_up || self.key_panel {
            self.key_panel = false;
            clear_keyboard_focus(&self.focus);
            crate::mobile::Mobile::dismiss_keyboard(window, cx);
            cx.notify();
        } else {
            self.show_system_keyboard(window, cx);
        }
    }

    fn soft_key(&mut self, action: Action, cx: &mut Context<Self>) {
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        match action {
            Action::Key(key) => self.send_key(TerminalKey {
                name: key.name.into(),
                shift: key.shift,
                control: key.control,
                ..Default::default()
            }),
            Action::Text(text) => self.commit_text(text, cx),
            Action::StickyControl => self.sticky_control = !self.sticky_control,
            Action::StickyAlt => self.sticky_alt = !self.sticky_alt,
            Action::Paste => self.paste_clipboard(cx),
        }
        cx.notify();
    }

    fn soft_key_button(
        &self,
        key: &'static SoftKey,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Button {
        let (selected, accessible) = match key.action {
            Action::StickyControl if self.sticky_control => (true, "Control on for next key"),
            Action::StickyControl => (false, "Control off"),
            Action::StickyAlt if self.sticky_alt => (true, "Alt on for next key"),
            Action::StickyAlt => (false, "Alt off"),
            _ => (false, key.accessible),
        };
        let cap = keycap(key.id, palette, cx);
        match key.glyph {
            Some(glyph) => cap.child(arcade::key_glyph(palette.fg, glyph.pixels())),
            None => cap.label(key.label),
        }
        .selected(selected)
        .when(selected, |key| key.border_color(rgb(palette.accent)))
        .accessibility_label(accessible)
        .on_click(cx.listener(move |terminal, _, _, cx| terminal.soft_key(key.action, cx)))
    }

    /// One scrolling row of soft keys right above the system keyboard, or at
    /// the bottom while it is hidden, with the keyboard keys pinned at its end.
    fn accessory_row(
        &self,
        keyboard_up: bool,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let input_focus = self.focus.clone();
        let input_target = cx.entity();
        let dismiss = keyboard_up && self.focus.is_focused(window);
        div()
            .relative()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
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
                div()
                    .id("terminal-accessory")
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .overflow_x_scroll()
                    .children(
                        soft_keys::ACCESSORY
                            .iter()
                            .map(|key| self.soft_key_button(key, palette, cx)),
                    ),
            )
            .child(
                keycap("terminal-more-keys", palette, cx)
                    .label(if self.key_panel { "ABC" } else { "•••" })
                    .accessibility_label(if self.key_panel {
                        "Show system keyboard"
                    } else {
                        "More keys"
                    })
                    .on_click(cx.listener(|terminal, _, window, cx| {
                        terminal.toggle_key_panel(window, cx);
                    })),
            )
            .child(
                keycap("terminal-keyboard", palette, cx)
                    .child(arcade::keyboard_glyph(
                        palette.fg,
                        dismiss || self.key_panel,
                    ))
                    .accessibility_label(if dismiss || self.key_panel {
                        "Hide keyboard"
                    } else {
                        "Show keyboard"
                    })
                    .on_click(cx.listener(|terminal, _, window, cx| {
                        terminal.toggle_keyboard(window, cx);
                    })),
            )
    }

    /// Extended keys in the system keyboard's place, at the keyboard's height.
    fn key_panel_view(
        &self,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id("terminal-key-panel")
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_2()
            .h(self.panel_height(window))
            .p(px(8.))
            .rounded(px(arcade::CONTROL_RADIUS))
            .bg(rgb(palette.nav))
            .border_1()
            .border_color(rgb(palette.line))
            .overflow_y_scroll()
            // Keep terminal focus when a tap lands on the panel padding or gaps.
            .on_any_mouse_down(|_, window, _| window.prevent_default())
            .child(
                div().flex().child(
                    keycap("terminal-key-abc", palette, cx)
                        .label("ABC")
                        .accessibility_label("Show system keyboard")
                        .on_click(cx.listener(|terminal, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            terminal.show_system_keyboard(window, cx);
                        })),
                ),
            )
            .children(soft_keys::PANEL.iter().map(|(section, keys)| {
                div()
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .gap_1()
                    .child(arcade::eyebrow(palette, Tone::Muted, *section, cx))
                    .child(
                        div().flex().flex_wrap().gap_1().children(
                            keys.iter()
                                .map(|key| self.soft_key_button(key, palette, cx)),
                        ),
                    )
            }))
    }

    fn phase_label(&self) -> (&'static str, Tone) {
        match self.phase {
            Phase::Choosing => ("CHOOSE", Tone::Muted),
            Phase::Connecting => ("CONNECTING", Tone::Accent),
            Phase::Review => ("REVIEW", Tone::Warning),
            Phase::Starting => ("STARTING", Tone::Accent),
            Phase::Running => ("LIVE", Tone::Success),
            Phase::Exited(_) => ("EXITED", Tone::Muted),
            Phase::Failed => ("FAILED", Tone::Error),
            Phase::Closed => ("CLOSED", Tone::Error),
        }
    }

    /// The program's title, or what this terminal was opened for.
    pub(crate) fn header_title(&self) -> &str {
        self.program_title
            .as_deref()
            .filter(|title| !title.is_empty())
            .unwrap_or(self.title())
    }

    /// The connection state and the terminal menu, for the screen header.
    pub(crate) fn header_controls(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let (label, tone) = self.phase_label();
        let (status, _) = self.status();
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .child(
                div()
                    .id("terminal-connection")
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .role(gpui::Role::Status)
                    .aria_label(status)
                    .child(
                        div()
                            .size(px(8.))
                            .rounded_full()
                            .bg(rgb(tone.color(palette))),
                    )
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(tone.color(palette)))
                            .child(label),
                    ),
            )
            .child(
                button("terminal-menu", "⋯")
                    .ghost()
                    .min_w(px(arcade::TOUCH_TARGET))
                    .selected(self.menu_open)
                    .accessibility_label(if self.menu_open {
                        "Close terminal menu"
                    } else {
                        "Terminal menu"
                    })
                    .on_click(cx.listener(|terminal, _, _, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        terminal.menu_open = !terminal.menu_open;
                        cx.notify();
                    })),
            )
    }

    /// Paste, copy, display options and closing: actions, not keys.
    fn menu(&self, palette: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.phase == Phase::Running;
        let closable = running;
        let item =
            |id: &'static str, label: &'static str| button(id, label).w_full().flex_shrink_0();
        // The terminal body can be shorter than the menu, as on a landscape
        // phone with the keyboard up. The frame spans the body; the card
        // stays no taller than it and scrolls, so every action stays reachable.
        let frame = div()
            .absolute()
            .top(px(4.))
            .bottom(px(4.))
            .right_0()
            .w(px(260.))
            .max_w_full()
            .flex()
            .flex_col();
        let card = arcade::card(palette)
            .id("terminal-menu-panel")
            .max_h_full()
            .min_h_0()
            .overflow_y_scroll()
            .gap_1()
            .p(px(8.))
            .border_color(rgb(palette.line_strong))
            .occlude()
            .when(running, |menu| {
                menu.child(item("terminal-menu-paste", "Paste").on_click(cx.listener(
                    |terminal, _, _, cx| {
                        terminal.menu_open = false;
                        terminal.paste_clipboard(cx);
                        cx.notify();
                    },
                )))
            })
            .when(self.grid.is_some(), |menu| {
                menu.child(
                    item(
                        "terminal-copy-selection",
                        if self.copy_feedback.is_some() {
                            "Copied ✓"
                        } else {
                            "Copy selection"
                        },
                    )
                    .disabled(!self.can_copy())
                    // The menu stays open to show "Copied ✓".
                    .on_click(cx.listener(|terminal, _, _, cx| terminal.copy_selection(cx))),
                )
                .child(
                    item(
                        "terminal-display-options",
                        if self.show_display_controls {
                            "Close display options"
                        } else {
                            "Display options"
                        },
                    )
                    .on_click(cx.listener(|terminal, _, window, cx| {
                        terminal.menu_open = false;
                        if terminal.show_display_controls {
                            terminal.close_display_controls(window, cx);
                        } else {
                            terminal.show_display_controls = true;
                            cx.notify();
                        }
                    })),
                )
            })
            .when(running && self.allow_clipboard_reads, |menu| {
                menu.child(
                    item("terminal-revoke-clipboard", "Ask before clipboard reads").on_click(
                        cx.listener(|terminal, _, _, cx| {
                            terminal.allow_clipboard_reads = false;
                            terminal.menu_open = false;
                            cx.notify();
                        }),
                    ),
                )
            })
            .when(closable, |menu| {
                menu.child(
                    item("terminal-disconnect", "Close terminal")
                        .danger()
                        .accessibility_label("End the terminal process")
                        .on_click(cx.listener(|terminal, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
                            terminal.menu_open = false;
                            terminal.close(window, cx);
                        })),
                )
            })
            .child(
                item("terminal-menu-close", "Close menu").on_click(cx.listener(
                    |terminal, _, _, cx| {
                        terminal.menu_open = false;
                        cx.notify();
                    },
                )),
            );
        frame.child(card)
    }

    /// Status and menu for a terminal shown inside another screen.
    fn inline_toolbar(&mut self, palette: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child(SharedString::from(
                        self.program_title
                            .clone()
                            .unwrap_or_else(|| self.context.clone()),
                    )),
            )
            .child(self.header_controls(cx))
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

/// A small terminal key cap with a crisp bottom bevel.
fn keycap(id: &'static str, palette: Palette, cx: &gpui::App) -> Button {
    Button::new(id)
        .min_h(px(arcade::TOUCH_TARGET))
        .min_w(px(40.))
        .px(px(8.))
        .flex_shrink_0()
        .font_family(cx.theme().mono_font_family.clone())
        .border_b(px(2.))
        .border_color(rgb(palette.line_strong))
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

    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        !self.key_panel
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
            let focused = self.in_use(window);
            if self.focused != focused && self.operate(Input::Focus { focused }) {
                self.focused = focused;
                if focused {
                    self.size = None;
                }
            }
        }
        let keyboard_up = self.observe_keyboard(window);
        let (status, danger) = self.status();
        let running = self.phase == Phase::Running;
        let ended = matches!(self.phase, Phase::Exited(_) | Phase::Failed | Phase::Closed);
        let reconnect = ended && !matches!(self.request, OpenTerminal::ReviewedApproval { .. });
        let active = !ended && self.phase != Phase::Choosing;
        let review = self.review.clone().filter(|_| self.phase == Phase::Review);
        let reviewing = review.is_some();
        let in_header = self.in_header();
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_1()
            .when(!in_header && !reviewing, |view| {
                view.child(self.inline_toolbar(palette, cx))
            })
            // While the terminal runs, the header dot carries its state and
            // the screen gets the space.
            .when(!running && !reviewing, |view| {
                view.child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_shrink_0()
                        .gap_1()
                        .when(in_header, |status| {
                            status.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_xs()
                                    .text_color(rgb(palette.muted))
                                    .child(self.context.clone()),
                            )
                        })
                        .child(
                            div()
                                .id("terminal-status")
                                .text_sm()
                                .role(gpui::Role::Status)
                                .text_color(rgb(if danger { palette.error } else { palette.muted }))
                                .child(status),
                        ),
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
            .when(self.grid.is_some() && self.show_display_controls, |view| {
                view.child(self.display_controls(cx))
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
                        view.child(self.accessory_row(keyboard_up, palette, window, cx))
                            .when(self.key_panel, |view| {
                                view.child(self.key_panel_view(palette, window, cx))
                            })
                    })
            })
            .when(!running, |view| {
                view.child(
                    div()
                        .id("terminal-controls")
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .flex_wrap()
                        .gap_2()
                        .when(reviewing, |row| {
                            row.child(
                                arcade::primary_keycap(
                                    button(
                                        "terminal-run",
                                        if self
                                            .review
                                            .as_ref()
                                            .is_some_and(|review| review.cancels_turn)
                                        {
                                            "Cancel turn and run"
                                        } else {
                                            "Run"
                                        },
                                    ),
                                    palette,
                                )
                                .on_click(cx.listener(|terminal, _, _, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Medium);
                                    terminal.run(cx);
                                })),
                            )
                        })
                        .when(active, |row| {
                            row.child(
                                button(
                                    "terminal-disconnect",
                                    if self.phase == Phase::Starting {
                                        "Close terminal"
                                    } else {
                                        "Cancel"
                                    },
                                )
                                .accessibility_label("End the terminal process")
                                .on_click(cx.listener(|terminal, _, window, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
                                    terminal.close(window, cx);
                                })),
                            )
                        })
                        .when(reconnect, |row| {
                            row.child(
                                arcade::primary_keycap(
                                    button("terminal-reconnect", "Reconnect"),
                                    palette,
                                )
                                .accessibility_label("Reconnect to the host terminal")
                                .on_click(cx.listener(|terminal, _, window, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Medium);
                                    terminal.reconnect(window, cx);
                                })),
                            )
                        }),
                )
            })
            .when(self.program_copied.is_some(), |view| {
                view.child(
                    div()
                        .id("terminal-program-copied")
                        .absolute()
                        .top(px(8.))
                        .right(px(8.))
                        .role(gpui::Role::Status)
                        .child(arcade::status_pill(palette, Tone::Success, "Copied", cx)),
                )
            })
            .when(self.menu_open, |view| view.child(self.menu(palette, cx)))
    }
}
