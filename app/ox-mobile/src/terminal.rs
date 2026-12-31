//! A live shell or reviewed native session on the paired host.
use crate::{
    arcade::{self, Palette, Tone},
    remote, terminal_commit,
    terminal_spelling::{self, Spelling},
    terminal_touch::{self, Kind, Reattach, Scrollback},
};
#[cfg(target_os = "android")]
use gpui::{AppContext as _, Entity};
use gpui::{
    Bounds, ClipboardItem, Context, ElementInputHandler, EntityInputHandler, EventEmitter,
    FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Pixels,
    Render, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, TextInputAction, TextInputConfiguration, UTF16Selection, Window, canvas, div,
    linear_color_stop, linear_gradient, prelude::FluentBuilder, px, relative, rgb, size,
};
#[cfg(target_os = "android")]
use gpui_component::input::{Textarea, TextareaState};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _,
    button::{Button, ButtonVariants as _},
    input::InputEvent,
};
use ox_desk_core::{host_protocol::Scope, runtime::Runtime};
use ox_host_web::{
    client::{Operator, PairedClient},
    terminal_protocol::{
        CLIPBOARD_ANSWER_TIME, ClientTheme, Event, Grid, Input, MAX_COLS, MAX_ROWS, MIN_COLS,
        MIN_ROWS, OpenTerminal, Pointer, PointerAction, PointerButton, TerminalKey, TerminalNotice,
        TerminalSession, TerminalTarget, corrects_words, prompt_text,
    },
};
use std::{
    cell::Cell,
    io,
    ops::Range,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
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
        crate::android_ime::set_prose_focus(false);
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

/// Between two presses of a held key: about the rate of a hardware keyboard.
const KEY_REPEAT: Duration = Duration::from_millis(60);

/// The well's padding and border around the grid.
const WELL_INSET_X: f32 = 13.;
const WELL_INSET_Y: f32 = 9.;

pub(crate) enum TerminalEvent {
    /// The user closed the terminal from its menu and it has ended.
    Closed,
}

/// Text waiting for the user's answer about a multi-line paste.
struct PendingPaste {
    text: String,
    from: PasteFrom,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PasteFrom {
    /// The clipboard, or a command suggested in the conversation.
    Elsewhere,
    /// The reviewed command card.
    Review,
    /// The compose line. `enter` runs it once it is pasted.
    Draft { enter: bool },
}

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
    kind: Kind,
    /// Text is written in the compose line and sent whole, instead of key by key.
    compose: bool,
    /// The compose line's text. Its editor is UIKit's, below the GPUI view.
    #[cfg(target_os = "ios")]
    draft: String,
    /// The compose line, created when it first opens.
    #[cfg(target_os = "android")]
    editor: Option<Editor>,
    /// Text an input method is still composing. It is shown at the cursor and
    /// reaches the program when it is committed.
    composing: Option<String>,
    /// The extended key panel takes the system keyboard's place.
    key_panel: bool,
    /// Presses a held key again until the finger lifts.
    key_repeat: Option<Task<()>>,
    key_scroll: ScrollHandle,
    /// The last height of the system keyboard, for the key panel.
    keyboard_height: Option<Pixels>,
    keyboard_was_visible: bool,
    menu_open: bool,
    sticky_control: bool,
    sticky_alt: bool,
    pending_paste: Option<PendingPaste>,
    clipboard_request: Option<u64>,
    /// Clears `clipboard_request` when the host stops accepting its answer.
    /// Replacing it cancels the timer of an earlier request or connection.
    clipboard_expiry: Option<Task<()>>,
    allow_clipboard_reads: bool,
    theme: Option<ClientTheme>,
    focused: bool,
    visible: bool,
    program_title: Option<String>,
    directory: Option<PathBuf>,
    notice: Option<String>,
    operator: Option<Arc<Operator>>,
    phase: Phase,
    review: Option<Review>,
    grid: Option<Grid>,
    grid_sequence: u64,
    display: display::Display,
    /// The terminal well as painted last, shared with the screen's own scroll
    /// handler: a pan that starts in it scrolls the terminal and nothing else.
    well: Rc<Cell<Bounds<Pixels>>>,
    /// A long press is choosing the selection.
    selecting: bool,
    scrollback: Scrollback,
    find_enter: Option<Subscription>,
    find_missed: bool,
    copy_feedback: Option<Task<()>>,
    /// Shows for a moment that a program copied something.
    program_copied: Option<Task<()>>,
    /// The agent that runs here, when this is an agent's session.
    runtime: Option<Runtime>,
    /// The user wants fixes for misspelled words.
    suggests: bool,
    /// The host can replace a word in the prompt.
    replaces_text: bool,
    spelling: Spelling,
    spelling_check: Option<Task<()>>,
    /// Says for a moment that a fix was refused.
    spelling_refused: Option<Task<()>>,
    /// The word whose actions are open, after holding its chip.
    spelling_actions: Option<String>,
    #[cfg(feature = "paired-terminal-smoke")]
    fix_place: Rc<Cell<Bounds<Pixels>>>,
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
    /// The user chose Close terminal and the host has not ended it yet.
    closed_by_user: bool,
    reattach: Reattach,
    /// The connection is being opened again behind the last screen.
    resuming: bool,
    /// The keyboard was up when the connection dropped.
    resume_keyboard: bool,
    _focus: Subscription,
    _blur: Subscription,
}

#[cfg(target_os = "android")]
struct Editor {
    state: Entity<TextareaState>,
    focus: FocusHandle,
    /// The fewest and most lines it takes, which follow the room there is.
    lines: (usize, usize),
    _events: Subscription,
}

impl EventEmitter<TerminalEvent> for Terminal {}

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
    pub(crate) fn composer_excerpt(&self) -> Option<String> {
        self.display.composer_excerpt(self.grid.as_ref()?)
    }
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
            self.pending_paste = Some(PendingPaste {
                text,
                from: PasteFrom::Elsewhere,
            });
        } else {
            self.send_paste(&text, PasteFrom::Elsewhere);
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
            #[cfg(target_os = "ios")]
            crate::mobile::end_native_editing();
            terminal.set_composing(None);
            terminal.key_repeat = None;
            terminal.forget_typing();
            #[cfg(target_os = "android")]
            if terminal.suggests {
                // GPUI reports a lost focus while it draws.
                cx.defer(|_| terminal_spelling::release());
            }
            crate::mobile::hide_keyboard_on_blur(window, cx);
            cx.notify();
        });
        #[cfg(target_os = "android")]
        let pinch = Some(Self::watch_pinch(&focus, window, cx));
        let kind = match &request {
            OpenTerminal::NativeSession { .. } => Kind::Agent,
            _ => Kind::Shell,
        };
        let mut terminal = Self {
            client,
            request,
            session: None,
            available: Vec::new(),
            context,
            focus,
            copied_command,
            kind,
            compose: crate::preferences::terminal_composes(kind),
            #[cfg(target_os = "ios")]
            draft: String::new(),
            #[cfg(target_os = "android")]
            editor: None,
            composing: None,
            key_panel: false,
            key_repeat: None,
            key_scroll: ScrollHandle::new(),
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
            directory: None,
            notice: None,
            operator: None,
            phase: Phase::Connecting,
            review: None,
            grid: None,
            grid_sequence: 0,
            display: display::Display::with_zoom(crate::preferences::terminal_zoom()),
            well: Rc::default(),
            selecting: false,
            scrollback: Scrollback::default(),
            find_enter: None,
            find_missed: false,
            copy_feedback: None,
            program_copied: None,
            runtime: None,
            suggests: crate::preferences::terminal_spelling(),
            replaces_text: false,
            spelling: Spelling::new(),
            spelling_check: None,
            spelling_refused: None,
            spelling_actions: None,
            #[cfg(feature = "paired-terminal-smoke")]
            fix_place: Rc::default(),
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
            closed_by_user: false,
            reattach: Reattach::default(),
            resuming: false,
            resume_keyboard: false,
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
        } else {
            self.reattach_if_dropped(window, cx);
        }
        cx.notify();
    }

    /// The app is in front again: a connection that died meanwhile comes back.
    pub(crate) fn activated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reattach.activated();
        self.reattach_if_dropped(window, cx);
    }

    fn reattach_if_dropped(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(session) = self.session.clone().filter(|_| {
            self.visible && !matches!(self.request, OpenTerminal::ReviewedApproval { .. })
        }) else {
            return false;
        };
        if !self.reattach.take(
            window.is_window_active(),
            crate::device_auth::Protection::Terminal.required(),
        ) {
            return false;
        }
        self.resuming = true;
        self.connect(OpenTerminal::Attach { session }, false, window, cx);
        true
    }

    /// Where the terminal was painted. A pan that starts there is its own.
    pub(crate) fn well(&self) -> Rc<Cell<Bounds<Pixels>>> {
        self.well.clone()
    }

    /// The terminal or its compose line holds the keyboard.
    pub(crate) fn is_terminal_focused(&self, window: &Window) -> bool {
        #[cfg(target_os = "android")]
        if self
            .editor
            .as_ref()
            .is_some_and(|editor| editor.focus.is_focused(window))
        {
            return true;
        }
        self.focus.is_focused(window)
    }

    /// The keyboard is up for this terminal.
    pub(crate) fn is_typing(&self, window: &Window) -> bool {
        Self::system_keyboard_height(window).is_some() && self.is_terminal_focused(window)
    }

    fn blur_keyboard(&self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.is_terminal_focused(window);
        clear_keyboard_focus(&self.focus);
        if focused {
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

    /// Open the compose line with a draft and leave the focus on the program.
    #[cfg(feature = "paired-terminal-smoke")]
    pub(crate) fn smoke_compose(
        &mut self,
        draft: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.compose = true;
        self.set_draft(draft, window, cx);
        cx.notify();
    }

    /// The chip, the actions open above it, and the chip's centre in pixels.
    #[cfg(feature = "paired-terminal-smoke")]
    pub(crate) fn smoke_fix(&self, scale: f32) -> serde_json::Value {
        let center = self.fix_place.get().center();
        let chip = self
            .offers_fixes()
            .then(|| self.spelling.chip(|| self.screen_text()))
            .flatten();
        serde_json::json!({
            "slot": self.offers_fixes(),
            "chip": chip.as_ref().map(|chip| chip.label()),
            "ready": chip.is_some_and(|chip| chip.ready),
            "refused": self.spelling_refused.is_some(),
            "at": [(f32::from(center.x) * scale) as i32, (f32::from(center.y) * scale) as i32],
        })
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
        self.session = match &request {
            OpenTerminal::Attach { session } => Some(session.clone()),
            _ => None,
        };
        self.runtime = match &request {
            OpenTerminal::NativeSession { scope, .. } => Some(scope.route.runtime),
            _ => None,
        };
        self.replaces_text = false;
        self.grid = None;
        self.grid_sequence = 0;
        self.key_panel = false;
        self.sticky_control = false;
        self.sticky_alt = false;
        self.program_title = None;
        self.directory = None;
        self.display = display::Display::with_zoom(crate::preferences::terminal_zoom());
        self.selecting = false;
        self.scrollback.reset();
        self.find_enter = None;
        self.find_missed = false;
        self.copy_feedback = None;
        self.resuming = false;
        self.resume_keyboard = false;
        self.reattach.finished();
        self.connect(request, choose, window, cx);
    }

    /// Connect to `request`. The last screen, the draft and the zoom stay, so
    /// that a dropped connection comes back to where it was.
    fn connect(
        &mut self,
        request: OpenTerminal,
        choose: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.opening = None;
        self.pump = None;
        self.available.clear();
        self.operator = None;
        self.review = None;
        self.menu_open = false;
        self.pending_paste = None;
        self.clipboard_request = None;
        self.clipboard_expiry = None;
        self.allow_clipboard_reads = false;
        self.notice = None;
        self.focused = false;
        self.program_copied = None;
        self.closed_by_user = false;
        self.set_composing(None);
        self.key_repeat = None;
        self.forget_typing();
        self.spelling.reset();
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
                // The terminal still runs on the host after a failed attempt
                // to get back to it.
                self.phase = if std::mem::take(&mut self.resuming) {
                    Phase::Closed
                } else {
                    Phase::Failed
                };
                self.blur_keyboard(window, cx);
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
                self.reattach.connected(Instant::now());
                let resumed = std::mem::take(&mut self.resuming);
                let keyboard = std::mem::take(&mut self.resume_keyboard);
                if self.visible {
                    // Coming back leaves the keyboard as it was.
                    if if resumed { keyboard } else { self.inline } {
                        self.show_input(window, cx);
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
                self.scrollback
                    .observe(viewport.scrolled_back, viewport.grid.cursor.is_some());
                self.grid = Some(viewport.grid);
                self.replaces_text = viewport.replaces_text;
                self.flush_insert(false, cx);
                true
            }
            Event::Error { error } => {
                self.pending_paste = None;
                self.error = Some(error);
                self.session = None;
                self.operator = None;
                self.phase = Phase::Failed;
                self.resuming = false;
                self.reattach.finished();
                self.blur_keyboard(window, cx);
                true
            }
            Event::Exit { exit } => {
                self.session = None;
                self.pending_paste = None;
                self.operator = None;
                self.phase = Phase::Exited(exit);
                self.resuming = false;
                self.reattach.finished();
                self.blur_keyboard(window, cx);
                if std::mem::take(&mut self.closed_by_user) && !self.inline {
                    cx.emit(TerminalEvent::Closed);
                }
                true
            }
            Event::Session { session } => {
                let kind = Kind::of(&session.target);
                if self.kind != kind {
                    self.kind = kind;
                    self.compose = crate::preferences::terminal_composes(kind);
                }
                self.runtime = match session.target {
                    TerminalTarget::NativeSession { scope, .. } => Some(scope.route.runtime),
                    _ => None,
                };
                self.session = Some(session.id);
                self.program_title = session.title;
                self.directory = Some(session.working_directory.unwrap_or(session.cwd));
                true
            }
            Event::Notice { notice } => {
                let bell_only = matches!(notice, TerminalNotice::Bell);
                self.notice(notice, window, cx);
                !bell_only
            }
            Event::Sessions { .. }
            | Event::Closed { .. }
            | Event::Login { .. }
            | Event::Unknown(_) => false,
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
                self.find_missed = !found;
                if found {
                    self.scrollback.jump();
                }
            }
            TerminalNotice::Replaced { id, outcome } => {
                if self.spelling.replaced(id, &outcome) {
                    self.show_refused_fix(cx);
                }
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
        self.follow_typing(&input);
        self.send_input(|operator| operator.operate(input))
    }

    /// Whether this terminal offers fixes for misspelled words.
    fn offers_fixes(&self) -> bool {
        self.suggests
            && self.replaces_text
            && !self.compose
            && self.runtime.is_some_and(corrects_words)
    }

    /// Keep up with what this phone types, only while fixes are offered.
    fn follow_typing(&mut self, input: &Input) {
        if self.offers_fixes() {
            let bracketed = self
                .grid
                .as_ref()
                .is_some_and(|grid| grid.presentation.bracketed_paste);
            self.spelling.follow(input, bracketed);
        } else {
            self.spelling.forget();
        }
    }

    fn forget_typing(&mut self) {
        self.spelling.forget();
        self.spelling_check = None;
        self.spelling_actions = None;
    }

    /// Ask about the word that just ended, after its keys are on their way.
    fn check_spelling(&mut self, cx: &mut Context<Self>) {
        let Some(check) = (self.spelling).take_check(crate::preferences::terminal_ignored_words)
        else {
            return;
        };
        self.spelling_check = Some(cx.spawn(async move |this, cx| {
            let id = check.id;
            let fix = terminal_spelling::suggestion(check).await;
            let _ = this.update(cx, |terminal, cx| {
                if terminal.spelling.answer(id, fix) {
                    cx.notify();
                }
            });
        }));
    }

    fn tap_fix(&mut self, cx: &mut Context<Self>) {
        self.spelling_actions = None;
        if let Some(replace) = self.spelling.tap() {
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
            if !self.type_input(replace) {
                self.spelling.reset();
            }
        }
        cx.notify();
    }

    fn show_refused_fix(&mut self, cx: &mut Context<Self>) {
        let timer = cx.background_executor().timer(Duration::from_secs(3));
        self.spelling_refused = Some(cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |terminal, cx| {
                terminal.spelling_refused = None;
                cx.notify();
            });
        }));
        cx.notify();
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
        self.key_repeat = None;
        if !matches!(self.phase, Phase::Exited(_) | Phase::Failed) {
            self.phase = Phase::Closed;
            self.resuming = false;
            if !self.closed_by_user {
                self.resume_keyboard |= self.is_typing(window);
                self.reattach.dropped(Instant::now());
                if self.reattach_if_dropped(window, cx) {
                    return;
                }
            } else if !self.inline {
                cx.emit(TerminalEvent::Closed);
            }
        }
        self.blur_keyboard(window, cx);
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
            if self.display.search_open() {
                self.close_find(window, cx);
            } else {
                self.open_find(window, cx);
            }
            cx.stop_propagation();
            return;
        }
        if display::Display::copy_shortcut(event) {
            self.copy_selection(cx);
            cx.stop_propagation();
            return;
        }
        if let Some(delta) = display::Display::zoom_shortcut(event) {
            self.zoom(delta, cx);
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
        if self.type_input(Input::Key { event: key }) {
            self.sticky_control = false;
            self.sticky_alt = false;
        }
    }

    fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = input::clipboard(cx) {
            self.paste(text, PasteFrom::Elsewhere, cx);
        } else {
            self.notice = Some("No text to paste.".into());
            cx.notify();
        }
    }

    /// Whether the text was sent now, rather than held for the user's answer.
    fn paste(&mut self, text: String, from: PasteFrom, cx: &mut Context<Self>) -> bool {
        if self.phase != Phase::Running || self.operator.is_none() {
            return false;
        }
        cx.notify();
        if input::confirm_paste(
            crate::preferences::confirm_multiline_terminal_paste(),
            self.grid
                .as_ref()
                .is_some_and(|grid| grid.presentation.bracketed_paste),
            &text,
        ) {
            self.pending_paste = Some(PendingPaste { text, from });
            false
        } else {
            self.pending_paste = None;
            self.send_paste(&text, from)
        }
    }

    fn send_paste(&mut self, text: &str, from: PasteFrom) -> bool {
        let paste = Input::Paste { text: text.into() };
        let sent = if matches!(from, PasteFrom::Draft { enter: true }) {
            // Enter follows a draft as its own key, and a held Control or Alt
            // still waits for the next key the user presses.
            self.follow_typing(&paste);
            self.follow_typing(&Input::Keys { text: "\r".into() });
            self.send_typed(|operator| operator.paste_and_enter(text))
        } else {
            self.type_input(paste)
        };
        if sent && matches!(from, PasteFrom::Review) {
            self.copied_command = None;
        }
        sent
    }

    /// Send the compose line: paste its text and, unless the user wants to go
    /// on at the prompt, press Enter. The draft stays in the line until it is
    /// sent, so a dropped connection or a refused paste cannot lose it.
    fn send_draft(&mut self, enter: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.draft_to_send(cx);
        if text.trim().is_empty() || self.pending_paste.is_some() {
            return;
        }
        if self.paste(text, PasteFrom::Draft { enter }, cx) {
            self.set_draft("", window, cx);
        }
    }

    /// The draft without the line breaks at its end, which would run it early.
    fn draft_to_send(&self, cx: &gpui::App) -> String {
        self.draft(cx).trim_end_matches(['\n', '\r']).to_owned()
    }

    fn answer_paste(&mut self, send: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(paste) = self.pending_paste.take() else {
            return;
        };
        if send
            && self.send_paste(&paste.text, paste.from)
            && matches!(paste.from, PasteFrom::Draft { .. })
            // What was written while the question was open is a new draft.
            && self.draft_to_send(cx) == paste.text
        {
            self.set_draft("", window, cx);
        }
        cx.notify();
    }

    fn commit_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if text.is_empty() {
            return;
        }
        if (self.sticky_control || self.sticky_alt)
            && let Some(key) = terminal_touch::sticky_key(text)
        {
            self.send_key(key);
        } else {
            let bracketed = self
                .grid
                .as_ref()
                .is_some_and(|grid| grid.presentation.bracketed_paste);
            let frames = terminal_commit::frames(text, self.runtime, bracketed);
            for frame in &frames {
                self.follow_typing(frame);
            }
            self.send_typed(|operator| operator.commit(frames));
        }
        cx.notify();
    }

    fn set_composing(&mut self, text: Option<String>) {
        self.display.set_composing(text.clone().map(Into::into));
        self.composing = text;
    }

    fn zoom(&mut self, delta: i8, cx: &mut Context<Self>) {
        let before = self.display.zoom_level();
        self.display.zoom(delta);
        let zoom = self.display.zoom_level();
        if zoom != before && crate::preferences::save_terminal_zoom(zoom).is_err() {
            self.notice = Some("The text size could not be saved for the next terminal.".into());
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
            self.zoom(zoom, cx);
            self.pinch_remainder -= f32::from(zoom) * step;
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
        let well = self.well.clone();
        let shift = self.grid_shift(line);
        let actions = self.selection_actions(shift, line, palette, cx);
        let live = self.live_button(palette, cx);

        let screen = arcade::mono_well(palette, cx)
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
            // The screen has no focus of its own to take: without this a tap
            // or a link would take it from the keyboard and close it.
            .capture_any_mouse_down(cx.listener(|terminal, _, window, _| {
                window.prevent_default();
                terminal.display.take_link_opened();
            }))
            .on_click(
                cx.listener(|terminal, event: &gpui::ClickEvent, window, cx| {
                    terminal.tap(event.position(), window, cx);
                }),
            )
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
                        if terminal
                            .grid
                            .as_ref()
                            .is_some_and(|grid| grid.presentation.mouse_tracking)
                        {
                            // The program gets the wheel.
                            terminal.spelling.forget();
                        }
                        terminal.scrollback.scroll(rows);
                        terminal.display.clear_selection();
                        cx.notify();
                    }
                    cx.stop_propagation();
                }),
            )
            .child(
                canvas(
                    move |bounds, window, cx| {
                        if well.replace(bounds).size != bounds.size {
                            // The rows in view depend on the height.
                            let this = this.clone();
                            window.defer(cx, move |_, cx| {
                                let _ = this.update(cx, |_, cx| cx.notify());
                            });
                        }
                        #[cfg(target_os = "android")]
                        crate::android_ime::set_terminal_pinch_area(
                            &pinch_focus,
                            if running { bounds } else { Default::default() },
                            window.scale_factor(),
                        );
                        if !running {
                            return;
                        }
                        let rows = ((f32::from(bounds.size.height) - 2. * WELL_INSET_Y)
                            / f32::from(line)) as u16;
                        let cols = ((f32::from(bounds.size.width) - 2. * WELL_INSET_X)
                            / f32::from(width)) as u16;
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
                div()
                    .flex_shrink_0()
                    .mt(px(-shift))
                    .when(self.resuming, |view| view.opacity(0.6))
                    .child(self.display.view(
                        grid,
                        [palette.fg, palette.nav, palette.accent],
                        font,
                        font_size,
                        size(width, line),
                        palette.motion,
                        cx,
                    ))
            }));
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(screen)
            .children(actions)
            .children(live)
            .children(self.fix_actions(palette, cx))
    }

    /// How far the grid moves up to keep the prompt above the keyboard.
    fn grid_shift(&self, line: Pixels) -> f32 {
        let Some(grid) = &self.grid else {
            return 0.;
        };
        terminal_touch::grid_shift(
            grid.cursor.map(|(row, _)| usize::from(row)),
            grid.rows
                .iter()
                .rposition(|row| row.cells.iter().any(|cell| !cell.text.trim().is_empty())),
            self.scrollback.reading_history(),
            f32::from(line),
            f32::from(self.well.get().size.height) - 2. * WELL_INSET_Y,
        )
    }

    /// A tap on the screen. It clears a selection, opens a link, or is a click
    /// for a program that reads the mouse; otherwise it asks for the keyboard.
    fn tap(&mut self, at: gpui::Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let opened_link = self.display.take_link_opened();
        if self.spelling_actions.take().is_some() {
            cx.notify();
            return;
        }
        let selected = self
            .grid
            .as_ref()
            .is_some_and(|grid| self.display.selected_rows(grid).is_some());
        if selected {
            self.display.clear_selection();
            cx.notify();
            return;
        }
        if opened_link || self.phase != Phase::Running {
            return;
        }
        if self
            .grid
            .as_ref()
            .is_some_and(|grid| grid.presentation.mouse_tracking)
            && let Some(cell) = self.display.cell_at(at)
        {
            for (action, pressed) in [
                (PointerAction::Press, true),
                (PointerAction::Release, false),
            ] {
                self.operate(Input::Mouse {
                    pointer: Pointer {
                        row: cell.row as u16,
                        column: cell.column as u16,
                        action,
                        button: Some(PointerButton::Left),
                        pressed,
                        shift: false,
                        control: false,
                        alt: false,
                        platform: false,
                    },
                });
            }
        }
        if !self.key_panel {
            self.show_input(window, cx);
        }
    }

    /// Copy and the other things to do with a selection, right beside it.
    fn selection_actions(
        &self,
        shift: f32,
        line: Pixels,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        const PADDING: f32 = 4.;
        let grid = self.grid.as_ref()?;
        let selected = self
            .display
            .selected_rows(grid)
            .filter(|_| !self.display.selecting() && self.can_copy());
        let line = f32::from(line);
        let row_top = |row: usize| WELL_INSET_Y + row as f32 * line - shift;
        let (first, last) = selected?;
        let top = terminal_touch::selection_bar_top(
            row_top(first),
            row_top(last + 1),
            arcade::TOUCH_TARGET + 2. * (PADDING + 1.),
            f32::from(self.well.get().size.height),
        );
        Some(
            div()
                .absolute()
                .top(px(top))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .id("terminal-selection-actions")
                        .flex()
                        .gap_1()
                        .p(px(PADDING))
                        .rounded(px(arcade::CONTROL_RADIUS))
                        .bg(rgb(palette.panel))
                        .border_1()
                        .border_color(rgb(palette.line_strong))
                        .occlude()
                        // Its buttons act on the selection, not on the focus.
                        .on_any_mouse_down(|_, window, _| window.prevent_default())
                        .child(
                            button("terminal-selection-copy", "Copy").on_click(cx.listener(
                                |terminal, _, _, cx| {
                                    terminal.copy_selection(cx);
                                    terminal.display.clear_selection();
                                },
                            )),
                        )
                        .child(
                            button("terminal-selection-all", "Select all")
                                .ghost()
                                .accessibility_label("Select everything on screen")
                                .on_click(cx.listener(|terminal, _, _, cx| {
                                    terminal.select_all(cx);
                                })),
                        )
                        .when(self.phase == Phase::Running, |bar| {
                            bar.child(
                                button("terminal-selection-paste", "Paste")
                                    .ghost()
                                    .on_click(cx.listener(|terminal, _, _, cx| {
                                        terminal.display.clear_selection();
                                        terminal.paste_clipboard(cx);
                                        cx.notify();
                                    })),
                            )
                        }),
                ),
        )
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        if let Some(grid) = &self.grid {
            self.display.select_all(grid);
            cx.notify();
        }
    }

    /// The way back to the prompt after scrolling up, or word of a copy or a
    /// refused fix, in the same corner.
    fn live_button(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let grid = self.grid.as_ref()?;
        let corner = div()
            .absolute()
            .bottom(px(8.))
            .right(px(8.))
            .flex()
            .occlude();
        if self.spelling_refused.is_some() {
            return Some(
                corner.child(
                    div()
                        .id("terminal-fix-refused")
                        .role(gpui::Role::Status)
                        .px(px(12.))
                        .py(px(8.))
                        .rounded(px(arcade::CONTROL_RADIUS))
                        .bg(rgb(palette.panel))
                        .border_1()
                        .border_color(rgb(palette.line_strong))
                        .text_sm()
                        .child("Prompt changed, nothing sent."),
                ),
            );
        }
        if self.program_copied.is_some() || self.copy_feedback.is_some() && !self.can_copy() {
            return Some(
                corner.child(
                    div()
                        .id("terminal-copied")
                        .role(gpui::Role::Status)
                        .child(arcade::status_pill(palette, Tone::Success, "Copied", cx)),
                ),
            );
        }
        (self.phase == Phase::Running
            && self
                .scrollback
                .offers_live(grid.cursor.is_some(), grid.presentation.mouse_tracking))
        .then(|| {
            corner.child(
                keycap("terminal-live", palette, cx)
                    .gap(px(6.))
                    .bg(rgb(palette.panel))
                    .child(arcade::key_glyph(
                        palette.fg,
                        soft_keys::Glyph::Down.pixels(),
                    ))
                    .child("Live")
                    .accessibility_label("Return to the live end of the terminal")
                    .on_click(cx.listener(|terminal, _, _, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        let scrolled_rows = terminal.scrollback.rows();
                        if terminal.operate(Input::ScrollToBottom { scrolled_rows }) {
                            terminal.scrollback.return_to_live();
                            terminal.scroll_remainder = 0.;
                            terminal.display.clear_selection();
                        }
                        cx.notify();
                    })),
            )
        })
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

    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu_open = false;
        self.key_panel = false;
        if self.display.font_field().is_some() {
            self.display.toggle_font_field(window, cx);
        }
        if !self.display.search_open() {
            self.display.toggle_search(window, cx);
        }
        self.find_missed = false;
        self.find_enter = self.display.search_input().cloned().map(|field| {
            cx.subscribe_in(&field, window, |terminal, _, event: &InputEvent, _, cx| {
                match event {
                    // The newest output is the likely place, so go up from it.
                    InputEvent::PressEnter { shift, .. } => terminal.find(!shift, cx),
                    InputEvent::Change => terminal.find_missed = false,
                    _ => {}
                }
            })
        });
        crate::mobile::show_keyboard();
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.display.search_open() {
            self.display.toggle_search(window, cx);
        }
        self.find_enter = None;
        self.find_missed = false;
        crate::mobile::Mobile::dismiss_keyboard(window, cx);
        cx.notify();
    }

    fn find(&mut self, backwards: bool, cx: &mut Context<Self>) {
        let Some(query) = self.display.query(cx) else {
            return;
        };
        self.find_missed = false;
        if self.operate(Input::Find {
            query: query.to_string(),
            backwards,
        }) {
            self.display.clear_selection();
        }
        cx.notify();
    }

    fn jump_prompt(&mut self, backwards: bool, cx: &mut Context<Self>) {
        if self.operate(Input::JumpPrompt { backwards }) {
            self.scrollback.jump();
            self.display.clear_selection();
        }
        cx.notify();
    }

    /// Find's own row, so that the results it moves to stay in view.
    fn find_bar(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let (field, focus) = self
            .display
            .search_field()
            .zip(self.display.search_focus(cx))?;
        Some(
            div()
                .id("terminal-find-bar")
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(crate::keyboard_on_tap(field, focus)),
                )
                .when(self.find_missed, |bar| {
                    bar.child(
                        div()
                            .id("terminal-find-missed")
                            .role(gpui::Role::Status)
                            .flex_shrink_0()
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child("No match"),
                    )
                })
                .children(
                    [
                        (
                            "terminal-prev-match",
                            soft_keys::Glyph::Up,
                            "Previous match",
                            true,
                        ),
                        (
                            "terminal-next-match",
                            soft_keys::Glyph::Down,
                            "Next match",
                            false,
                        ),
                    ]
                    .map(|(id, glyph, label, backwards)| {
                        keycap(id, palette, cx)
                            .child(arcade::key_glyph(palette.fg, glyph.pixels()))
                            .accessibility_label(label)
                            .on_click(cx.listener(move |terminal, _, _, cx| {
                                terminal.find(backwards, cx);
                            }))
                    }),
                )
                .child(
                    button("terminal-find-done", "Done")
                        .ghost()
                        .accessibility_label("Close find")
                        .on_click(cx.listener(|terminal, _, window, cx| {
                            terminal.close_find(window, cx);
                        })),
                ),
        )
    }

    fn open_font(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu_open = false;
        self.key_panel = false;
        if self.display.search_open() {
            self.close_find(window, cx);
        }
        if self.display.font_field().is_none() {
            self.display.toggle_font_field(window, cx);
        }
        crate::mobile::show_keyboard();
        cx.notify();
    }

    fn font_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let (field, focus) = self.display.font_field().zip(self.display.font_focus(cx))?;
        Some(
            div()
                .id("terminal-font-bar")
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(crate::keyboard_on_tap(field, focus)),
                )
                .child(
                    button("terminal-apply-font", "Apply")
                        .accessibility_label("Use this terminal font")
                        .on_click(cx.listener(|terminal, _, window, cx| {
                            terminal.display.apply_font(cx);
                            crate::mobile::Mobile::dismiss_keyboard(window, cx);
                            cx.notify();
                        })),
                )
                .child(
                    button("terminal-font-cancel", "Cancel")
                        .ghost()
                        .on_click(cx.listener(|terminal, _, window, cx| {
                            terminal.display.toggle_font_field(window, cx);
                            crate::mobile::Mobile::dismiss_keyboard(window, cx);
                            cx.notify();
                        })),
                ),
        )
    }

    /// Something of the terminal's own that Back closes before it leaves.
    pub(crate) fn has_layer(&self) -> bool {
        self.menu_open
            || self.spelling_actions.is_some()
            || self.key_panel
            || self.display.search_open()
            || self.display.font_field().is_some()
    }

    /// Close what [`Self::has_layer`] found, the one in front first.
    pub(crate) fn close_layer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu_open {
            self.menu_open = false;
        } else if self.spelling_actions.take().is_some() {
            // The word keeps its chip.
        } else if self.display.search_open() {
            self.close_find(window, cx);
        } else if self.display.font_field().is_some() {
            self.display.toggle_font_field(window, cx);
            crate::mobile::Mobile::dismiss_keyboard(window, cx);
        } else {
            self.key_panel = false;
        }
        cx.notify();
    }

    fn can_copy(&self) -> bool {
        self.grid
            .as_ref()
            .is_some_and(|grid| self.display.selected_text(grid).is_some())
    }

    /// Send what the user typed or pasted. The host follows it to the live end,
    /// and a selection made before it no longer matters.
    fn type_input(&mut self, input: Input) -> bool {
        self.follow_typing(&input);
        self.send_typed(|operator| match input {
            Input::Keys { text } => operator.keys(&text),
            Input::Key { event } => operator.key(event),
            Input::Paste { text } => operator.paste(&text),
            input => operator.operate(input),
        })
    }

    fn send_typed(&mut self, send: impl FnOnce(&Operator) -> io::Result<()>) -> bool {
        self.spelling_actions = None;
        let sent = self.send_input(send);
        if sent {
            self.display.clear_selection();
            self.scrollback.reset();
            self.scroll_remainder = 0.;
        }
        sent
    }

    fn send_input(&mut self, send: impl FnOnce(&Operator) -> io::Result<()>) -> bool {
        if self.phase != Phase::Running {
            return false;
        }
        let Some(operator) = &self.operator else {
            return false;
        };
        self.error = send(operator).err().map(|error| error.to_string());
        if self.error.is_some() {
            self.spelling.forget();
        }
        self.error.is_none()
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(operator) = &self.operator
            && matches!(self.phase, Phase::Running | Phase::Starting)
        {
            self.error = operator.close().err().map(|error| error.to_string());
            self.closed_by_user = self.error.is_none();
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
        self.resuming = false;
        self.reattach.finished();
        cx.notify();
    }

    fn reconnect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let exited = matches!(self.phase, Phase::Exited(_));
        self.open(
            self.session.clone(),
            self.session.is_none() && !exited,
            window,
            cx,
        );
    }

    fn status(&self) -> (SharedString, bool) {
        match self.phase {
            Phase::Choosing => (
                "Choose a running terminal or start a new one.".into(),
                false,
            ),
            Phase::Connecting if self.resuming => ("Reconnecting…".into(), false),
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
                let (title, place) = terminal_touch::session_label(session);
                arcade::tappable_card(("resume-terminal", index), palette, false)
                    .child(div().min_w_0().truncate().child(title))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child(place),
                    )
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
                                terminal.paste(review.command, PasteFrom::Review, cx);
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
        } else if self.keyboard_was_visible && self.is_terminal_focused(window) {
            #[cfg(target_os = "ios")]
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

    /// Bring up the keyboard for the way this terminal takes text.
    fn show_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.compose {
            self.edit_draft(window, cx);
        } else {
            self.show_system_keyboard(window, cx);
        }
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
            self.show_input(window, cx);
            return;
        }
        self.key_panel = true;
        self.set_composing(None);
        self.focus.focus(window, cx);
        if self.focus.is_focused(window) {
            set_keyboard_focus(&self.focus, Some(false));
        }
        #[cfg(target_os = "ios")]
        crate::mobile::end_native_editing();
        crate::mobile::hide_keyboard_now();
        cx.notify();
    }

    fn toggle_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        let keyboard_up = self.is_typing(window);
        if !keyboard_up && !self.key_panel {
            self.show_input(window, cx);
            return;
        }
        self.key_panel = false;
        #[cfg(target_os = "ios")]
        {
            // The terminal keeps the focus, so a hardware keyboard goes on
            // working without the one on screen.
            self.set_composing(None);
            set_keyboard_focus(&self.focus, Some(false));
            crate::mobile::end_native_editing();
            crate::mobile::hide_keyboard_now();
        }
        #[cfg(target_os = "android")]
        {
            clear_keyboard_focus(&self.focus);
            crate::mobile::Mobile::dismiss_keyboard(window, cx);
        }
        cx.notify();
    }

    /// Switch between the compose line and direct typing for this kind of
    /// terminal. A draft waits for the compose line to come back.
    fn toggle_compose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        let keyboard_up = self.is_typing(window);
        self.compose = !self.compose;
        self.set_composing(None);
        if crate::preferences::save_terminal_composes(self.kind, self.compose).is_err() {
            self.notice = Some("The input choice could not be saved for the next terminal.".into());
        }
        if keyboard_up || self.compose && !self.key_panel {
            self.show_input(window, cx);
        } else if !self.compose {
            self.focus_keyboard(window, cx);
        }
        cx.notify();
    }

    fn soft_key(&mut self, action: Action, cx: &mut Context<Self>) {
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        match action {
            Action::Key(key) => self.send_key(soft_key_event(key)),
            Action::Text(text) => self.commit_text(text, cx),
            Action::StickyControl => self.sticky_control = !self.sticky_control,
            Action::StickyAlt => self.sticky_alt = !self.sticky_alt,
            Action::Paste => self.paste_clipboard(cx),
        }
        cx.notify();
    }

    /// Press a held key until the finger lifts.
    fn repeat_key(&mut self, action: Action, cx: &mut Context<Self>) {
        self.soft_key(action, cx);
        let Action::Key(key) = action else {
            return;
        };
        self.key_repeat = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(KEY_REPEAT).await;
                let sent = this.update(cx, |terminal, cx| {
                    terminal.send_key(soft_key_event(key));
                    cx.notify();
                    terminal.phase == Phase::Running && terminal.error.is_none()
                });
                if !sent.unwrap_or(false) {
                    break;
                }
            }
        }));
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
        .when(
            matches!(key.action, Action::Key(key) if key.repeats()),
            |cap| {
                // Press the key again until the finger lifts.
                cap.child(on_hold(
                    move |terminal, cx| terminal.repeat_key(key.action, cx),
                    |terminal| terminal.key_repeat = None,
                    cx,
                ))
            },
        )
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
        let dismiss = keyboard_up && self.is_terminal_focused(window);
        let more = self.key_scroll.max_offset().x + self.key_scroll.offset().x > px(1.);
        div()
            .relative()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .track_focus(&self.focus)
            // A tap between two keys leaves the focus with the compose line.
            .on_any_mouse_down(|_, window, _| window.prevent_default())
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
                    .relative()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .id("terminal-accessory")
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .overflow_x_scroll()
                            .track_scroll(&self.key_scroll)
                            .children(
                                soft_keys::ACCESSORY
                                    .iter()
                                    .map(|key| self.soft_key_button(key, palette, cx)),
                            ),
                    )
                    // The row goes on past its edge.
                    .when(more, |row| {
                        let edge = gpui::Hsla::from(rgb(palette.bg));
                        row.child(div().absolute().top_0().bottom_0().right_0().w(px(28.)).bg(
                            linear_gradient(
                                90.,
                                linear_color_stop(edge.opacity(0.), 0.),
                                linear_color_stop(edge, 1.),
                            ),
                        ))
                    }),
            )
            // Its place is kept while fixes are on, so that a chip moves no key.
            .when(self.offers_fixes(), |row| {
                row.child(self.fix_slot(palette, window, cx))
            })
            .child(
                keycap("terminal-compose", palette, cx)
                    .label("Aa")
                    .selected(self.compose)
                    .when(self.compose, |key| key.border_color(rgb(palette.accent)))
                    .accessibility_label(if self.compose {
                        "Compose line on. Switch to direct typing"
                    } else {
                        "Compose line off. Write with autocorrect"
                    })
                    .on_click(cx.listener(|terminal, _, window, cx| {
                        terminal.toggle_compose(window, cx);
                    })),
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

    /// The chip that fixes the word typed last, or undoes that.
    fn fix_slot(
        &self,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        const PADDING: f32 = 6.;
        let width = terminal_spelling::slot_width(f32::from(window.viewport_size().width));
        // Two lines have to fit the height of a key, whatever the text size.
        let font_size = window.rem_size().as_f32().min(16.) * 0.8;
        let slot = div()
            .id("terminal-fix-slot")
            .w(px(width))
            .h(px(arcade::TOUCH_TARGET))
            .relative()
            .flex_shrink_0();
        #[cfg(feature = "paired-terminal-smoke")]
        let slot = {
            let place = self.fix_place.clone();
            slot.child(
                canvas(move |bounds, _, _| place.set(bounds), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
        };
        let Some(chip) = self.spelling.chip(|| self.screen_text()) else {
            return slot;
        };
        let (word, instead) = (chip.word.to_owned(), chip.instead.to_owned());
        let label = chip.label();
        let typed = chip.typed().to_owned();
        // A mono glyph is 0.6 em wide and the arrow takes about three.
        let columns = (width - 2. * PADDING - 2.) / (font_size * 0.6);
        let one_line = (word.chars().count() + instead.chars().count()) as f32 + 4. <= columns;
        let line = || div().max_w_full().min_w_0().truncate();
        let old = line().text_color(rgb(palette.muted)).child(word);
        let new = line().text_color(rgb(palette.fg)).child(instead);
        let arrow = || {
            div()
                .flex_shrink_0()
                .text_color(rgb(palette.muted))
                .child("->")
        };
        let content = div()
            .flex()
            .items_center()
            .justify_center()
            .max_w_full()
            .min_w_0()
            .text_size(px(font_size))
            .line_height(relative(1.25));
        let content = if chip.undo {
            content.child("undo")
        } else if one_line {
            content.gap(px(4.)).child(old).child(arrow()).child(new)
        } else {
            content.flex_col().child(old).child(
                div()
                    .flex()
                    .max_w_full()
                    .min_w_0()
                    .gap(px(4.))
                    .child(arrow())
                    .child(new),
            )
        };
        slot.child(
            keycap("terminal-fix", palette, cx)
                .w_full()
                .h(px(arcade::TOUCH_TARGET))
                .px(px(PADDING))
                .overflow_hidden()
                .disabled(!chip.ready)
                .child(content)
                .child(on_hold(
                    move |terminal, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        terminal.spelling_actions = Some(typed.clone());
                        cx.notify();
                    },
                    |_| {},
                    cx,
                ))
                .accessibility_label(label)
                .on_click(cx.listener(|terminal, _, _, cx| terminal.tap_fix(cx))),
        )
    }

    /// The text on the screen, a line for each row.
    fn screen_text(&self) -> String {
        let mut text = String::new();
        for row in self.grid.iter().flat_map(|grid| &grid.rows) {
            for cell in &row.cells {
                text.push_str(if cell.text.is_empty() {
                    " "
                } else {
                    &cell.text
                });
            }
            text.push('\n');
        }
        text
    }

    /// What else to do about a fix, above its chip after holding it.
    fn fix_actions(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let word = self.spelling_actions.clone()?;
        Some(
            div()
                .absolute()
                .bottom(px(4.))
                .left_0()
                .right_0()
                .flex()
                .justify_end()
                .child(
                    div()
                        .id("terminal-fix-actions")
                        .flex()
                        .flex_wrap()
                        .justify_end()
                        .gap_1()
                        .p(px(4.))
                        .rounded(px(arcade::CONTROL_RADIUS))
                        .bg(rgb(palette.panel))
                        .border_1()
                        .border_color(rgb(palette.line_strong))
                        .occlude()
                        .on_any_mouse_down(|_, window, _| window.prevent_default())
                        .child(
                            button("terminal-fix-ignore", "Ignore this word")
                                .accessibility_label(format!("Never offer a fix for {word}"))
                                .on_click(cx.listener(move |terminal, _, _, cx| {
                                    terminal.spelling_actions = None;
                                    let words = terminal.spelling.ignore(
                                        &word,
                                        crate::preferences::terminal_ignored_words(),
                                    );
                                    if crate::preferences::save_terminal_ignored_words(&words)
                                        .is_err()
                                    {
                                        terminal.notice =
                                            Some("The ignored word could not be saved.".into());
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            button("terminal-fix-off", "Turn off")
                                .accessibility_label("Turn off spelling in agent terminals")
                                .on_click(cx.listener(|terminal, _, _, cx| {
                                    terminal.spelling_actions = None;
                                    if crate::preferences::save_terminal_spelling(false).is_err() {
                                        terminal.notice =
                                            Some("The spelling choice could not be saved.".into());
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(button("terminal-fix-close", "Close").ghost().on_click(
                            cx.listener(|terminal, _, _, cx| {
                                terminal.spelling_actions = None;
                                cx.notify();
                            }),
                        )),
                ),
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
                            terminal.show_input(window, cx);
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
            Phase::Connecting if self.resuming => ("RECONNECTING", Tone::Accent),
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

    /// Where the running terminal is, for a second line in the header.
    pub(crate) fn header_context(&self) -> Option<String> {
        if self.phase != Phase::Running && !self.resuming {
            return None;
        }
        let directory = self.directory.as_ref()?.display().to_string();
        Some(terminal_touch::path_tail(&directory))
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

    /// Actions on the text, on the view and on the terminal itself: not keys.
    fn menu(&self, palette: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.phase == Phase::Running;
        let can_copy = self.can_copy();
        let has_draft = self.compose && !self.draft(cx).trim().is_empty();
        let item =
            |id: &'static str, label: &'static str| button(id, label).w_full().flex_shrink_0();
        let section = |label: &'static str| {
            arcade::eyebrow(palette, Tone::Muted, label, cx)
                .flex_shrink_0()
                .pt(px(4.))
        };
        let pair = || div().flex().flex_shrink_0().gap_1();
        // The terminal body can be shorter than the menu, as on a landscape
        // phone with the keyboard up. The frame spans the body; the card
        // stays no taller than it and scrolls, so every action stays reachable.
        let frame = div()
            .absolute()
            .top(px(4.))
            .bottom(px(4.))
            .right_0()
            .w(px(280.))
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
            .when(self.grid.is_some() || running, |menu| {
                menu.child(section("EDIT"))
            })
            .when(running, |menu| {
                menu.child(item("terminal-menu-paste", "Paste").on_click(cx.listener(
                    |terminal, _, _, cx| {
                        terminal.menu_open = false;
                        terminal.paste_clipboard(cx);
                        cx.notify();
                    },
                )))
            })
            .when(running && has_draft, |menu| {
                menu.child(
                    item("terminal-insert-draft", "Insert draft")
                        .accessibility_label("Place the draft at the prompt without Enter")
                        .on_click(cx.listener(|terminal, _, window, cx| {
                            terminal.menu_open = false;
                            terminal.send_draft(false, window, cx);
                            cx.notify();
                        })),
                )
            })
            .when(self.grid.is_some(), |menu| {
                menu.child(
                    pair()
                        .child(
                            button(
                                "terminal-copy-selection",
                                if self.copy_feedback.is_some() {
                                    "Copied ✓"
                                } else {
                                    "Copy"
                                },
                            )
                            .flex_1()
                            .accessibility_label("Copy selection")
                            .disabled(!can_copy)
                            // The menu stays open to show "Copied ✓".
                            .on_click(
                                cx.listener(|terminal, _, _, cx| terminal.copy_selection(cx)),
                            ),
                        )
                        .child(
                            button("terminal-select-all", "Select all")
                                .flex_1()
                                .accessibility_label("Select everything on screen")
                                .on_click(cx.listener(|terminal, _, _, cx| {
                                    terminal.menu_open = false;
                                    terminal.select_all(cx);
                                })),
                        ),
                )
            })
            .when(running, |menu| {
                menu.child(
                    item("terminal-copy-command-output", "Copy command output")
                        .disabled(!can_copy)
                        .on_click(cx.listener(|terminal, _, _, cx| {
                            if let Some(position) = terminal.display.selection_origin() {
                                terminal.menu_open = false;
                                terminal.operate(Input::CopyCommandOutput {
                                    sequence: terminal.grid_sequence,
                                    row: position.row as u16,
                                    column: position.column as u16,
                                });
                                cx.notify();
                            }
                        })),
                )
                .when(!can_copy, |menu| {
                    menu.child(
                        div()
                            .flex_shrink_0()
                            .px(px(8.))
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child("Hold a word in the output to copy all of it."),
                    )
                })
                .child(section("FIND"))
                .child(item("terminal-find", "Find in terminal").on_click(
                    cx.listener(|terminal, _, window, cx| terminal.open_find(window, cx)),
                ))
                .child(
                    pair().children(
                        [
                            ("terminal-prev-prompt", "Prompt up", "Previous prompt", true),
                            ("terminal-next-prompt", "Prompt down", "Next prompt", false),
                        ]
                        .map(|(id, label, accessible, backwards)| {
                            button(id, label)
                                .flex_1()
                                .accessibility_label(accessible)
                                .on_click(cx.listener(move |terminal, _, _, cx| {
                                    terminal.jump_prompt(backwards, cx);
                                }))
                        }),
                    ),
                )
            })
            .when(self.grid.is_some(), |menu| {
                menu.child(section("VIEW")).child(
                    pair()
                        .children(
                            [
                                ("terminal-zoom-out", "−", "Smaller text", -1),
                                ("terminal-zoom-reset", "Size", "Default text size", 0),
                                ("terminal-zoom-in", "+", "Larger text", 1),
                            ]
                            .map(|(id, label, accessible, delta)| {
                                button(id, label)
                                    .flex_1()
                                    .accessibility_label(accessible)
                                    .on_click(cx.listener(move |terminal, _, _, cx| {
                                        terminal.zoom(delta, cx);
                                    }))
                            }),
                        )
                        .child(
                            button("terminal-font", "Font")
                                .flex_1()
                                .accessibility_label("Terminal font")
                                .on_click(cx.listener(|terminal, _, window, cx| {
                                    terminal.open_font(window, cx);
                                })),
                        ),
                )
            })
            .when(running, |menu| {
                menu.child(section("SESSION"))
                    .when(self.session.is_some(), |menu| {
                        menu.child(item("terminal-new-here", "New shell here").on_click(
                            cx.listener(|terminal, _, window, cx| {
                                if let Some(session) = terminal.session.clone() {
                                    terminal.menu_open = false;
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
                    .when(self.allow_clipboard_reads, |menu| {
                        menu.child(
                            item("terminal-revoke-clipboard", "Ask before clipboard reads")
                                .on_click(cx.listener(|terminal, _, _, cx| {
                                    terminal.allow_clipboard_reads = false;
                                    terminal.menu_open = false;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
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
                item("terminal-menu-close", "Close menu")
                    .ghost()
                    .on_click(cx.listener(|terminal, _, _, cx| {
                        terminal.menu_open = false;
                        cx.notify();
                    })),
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

/// The compose line on iPhone: a UIKit editor below the GPUI view, which
/// `Mobile` presents and reports from. The terminal keeps the GPUI focus.
#[cfg(target_os = "ios")]
impl Terminal {
    /// The draft to present, while this terminal takes text through it.
    pub(crate) fn composer(&self) -> Option<&str> {
        (self.compose && (self.phase == Phase::Running || self.resuming))
            .then_some(self.draft.as_str())
    }

    pub(crate) fn can_send_draft(&self) -> bool {
        self.phase == Phase::Running && self.pending_paste.is_none()
    }

    fn draft(&self, _: &gpui::App) -> String {
        self.draft.clone()
    }

    fn set_draft(&mut self, text: &str, _: &mut Window, _: &mut Context<Self>) {
        self.draft = text.to_owned();
    }

    fn edit_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer_focused(window, cx);
        crate::mobile::begin_native_editing();
    }

    /// The editor has the keyboard. The terminal takes the GPUI focus with it,
    /// so the key row and a hardware keyboard's Escape act on this program.
    pub(crate) fn composer_focused(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.key_panel = false;
        self.focus.focus(window, cx);
        if self.focus.is_focused(window) {
            set_keyboard_focus(&self.focus, Some(false));
        }
        cx.notify();
    }

    pub(crate) fn composer_edited(&mut self, text: String) {
        self.draft = text;
    }

    pub(crate) fn composer_sent(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.draft = text;
        self.send_draft(true, window, cx);
        cx.notify();
    }

    /// Return or Backspace in an empty compose line is for the program.
    pub(crate) fn composer_key(&mut self, name: &str, cx: &mut Context<Self>) {
        self.send_key(TerminalKey {
            name: name.into(),
            ..Default::default()
        });
        cx.notify();
    }
}

/// The compose line on Android: a GPUI text area with its own focus.
#[cfg(target_os = "android")]
impl Terminal {
    fn draft(&self, cx: &gpui::App) -> String {
        self.editor
            .as_ref()
            .map(|editor| editor.state.read(cx).value().to_string())
            .unwrap_or_default()
    }

    fn set_draft(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.editor(window, cx).state.clone();
        state.update(cx, |state, cx| state.set_value(text.to_owned(), window, cx));
    }

    fn editor(&mut self, window: &mut Window, cx: &mut Context<Self>) -> &Editor {
        if self.editor.is_none() {
            use gpui::Focusable as _;
            let enter = crate::preferences::load_enter_key();
            let lines = Self::compose_lines(window);
            let state = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .submit_on_enter(enter == crate::preferences::EnterKey::Send)
                    .input_action(TextInputAction::Enter)
                    .auto_grow(lines.0, lines.1)
                    .placeholder("Write to the terminal")
            });
            let focus = state.focus_handle(cx);
            let events = cx.subscribe_in(&state, window, Self::editor_event);
            self.editor = Some(Editor {
                state,
                focus,
                lines,
                _events: events,
            });
        }
        self.editor.as_ref().expect("the editor was just created")
    }

    /// As many lines as the message composer gets in the same room.
    fn compose_lines(window: &Window) -> (usize, usize) {
        crate::mobile::android_room(window, crate::android_ime::bottom_px()).composer_lines()
    }

    fn editor_event(
        &mut self,
        _: &Entity<TextareaState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Focus => {
                self.key_panel = false;
                // Before the keyboard asks what kind of field this is.
                crate::android_ime::set_prose_focus(true);
            }
            InputEvent::Blur => crate::android_ime::set_prose_focus(false),
            InputEvent::Change if self.draft(cx) == "\n" => {
                // Return in an empty compose line is for the program.
                self.set_draft("", window, cx);
                self.composer_enter(cx);
            }
            InputEvent::PressEnter {
                secondary: false,
                shift: false,
            } if crate::preferences::load_enter_key() == crate::preferences::EnterKey::Send => {
                if self.draft(cx).trim().is_empty() {
                    self.composer_enter(cx);
                } else {
                    self.send_draft(true, window, cx);
                }
            }
            _ => {}
        }
        crate::mobile::keyboard(event, window, cx);
        cx.notify();
    }

    fn composer_enter(&mut self, cx: &mut Context<Self>) {
        self.send_key(TerminalKey {
            name: "enter".into(),
            ..Default::default()
        });
        cx.notify();
    }

    fn edit_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.key_panel = false;
        let focus = self.editor(window, cx).focus.clone();
        if focus.is_focused(window) {
            // Android's Back hid the keyboard and left the focus.
            crate::mobile::show_keyboard();
        } else {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    fn compose_row(
        &mut self,
        palette: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if !self.compose {
            return None;
        }
        let editor = self.editor(window, cx);
        let (state, focus) = (editor.state.clone(), editor.focus.clone());
        let lines = Self::compose_lines(window);
        if let Some(editor) = self.editor.as_mut().filter(|editor| editor.lines != lines) {
            editor.lines = lines;
            state.update(cx, |state, cx| state.set_auto_grow(lines.0, lines.1, cx));
        }
        let empty = state.read(cx).value().trim().is_empty();
        Some(
            div()
                .id("terminal-compose-line")
                .flex()
                .flex_shrink_0()
                .items_end()
                .gap_1()
                // The field takes its own taps. One beside it or on Send while
                // that is off would otherwise close the keyboard.
                .on_any_mouse_down(|_, window, _| window.prevent_default())
                // A hardware keyboard's Escape, and its arrows while there is
                // no draft to move in, are for the program.
                .capture_key_down(cx.listener(|terminal, event: &KeyDownEvent, window, cx| {
                    let draft_empty = terminal.draft(cx).is_empty();
                    if terminal_touch::passes_compose_line(
                        &event.keystroke.key,
                        event.keystroke.modifiers.control,
                        draft_empty,
                    ) {
                        terminal.key(event, window, cx);
                    }
                }))
                .child(div().flex_1().min_w_0().child(crate::keyboard_on_tap(
                    Textarea::new(&state).min_h(px(arcade::PRIMARY_HEIGHT)),
                    focus,
                )))
                .child(
                    arcade::primary_keycap(button("terminal-compose-send", "Send"), palette)
                        .min_h(px(arcade::PRIMARY_HEIGHT))
                        .disabled(empty || self.pending_paste.is_some())
                        .accessibility_label("Send to the terminal and press Enter")
                        .on_click(cx.listener(|terminal, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            terminal.send_draft(true, window, cx);
                        })),
                ),
        )
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        #[cfg(target_os = "android")]
        {
            crate::android_ime::clear_terminal_pinch(&self.focus);
            if self.editor.is_some() {
                crate::android_ime::set_prose_focus(false);
            }
        }
        clear_keyboard_focus(&self.focus);
    }
}

fn soft_key_event(key: soft_keys::Key) -> TerminalKey {
    TerminalKey {
        name: key.name.into(),
        shift: key.shift,
        control: key.control,
        ..Default::default()
    }
}

/// Claims a long press on the key it covers, until the finger lifts. A claimed
/// press is no tap, so the key does not also click.
fn on_hold<S, E>(started: S, ended: E, cx: &mut Context<Terminal>) -> impl IntoElement + use<S, E>
where
    S: Fn(&mut Terminal, &mut Context<Terminal>) + 'static,
    E: Fn(&mut Terminal) + 'static,
{
    let terminal = cx.entity().downgrade();
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            window.on_mouse_event(move |event: &gpui::LongPressEvent, phase, window, cx| {
                if phase != gpui::DispatchPhase::Bubble {
                    return;
                }
                match event.phase {
                    gpui::TouchPhase::Started if hitbox.is_hovered_at(event.position, window) => {
                        window.prevent_default();
                        cx.stop_propagation();
                        let _ = terminal.update(cx, |terminal, cx| started(terminal, cx));
                    }
                    gpui::TouchPhase::Ended | gpui::TouchPhase::Cancelled => {
                        let _ = terminal.update(cx, |terminal, _| ended(terminal));
                    }
                    _ => {}
                }
            });
        },
    )
    .absolute()
    .inset_0()
}

/// A small terminal key cap with a crisp bottom bevel.
fn keycap(id: &'static str, palette: Palette, cx: &gpui::App) -> Button {
    Button::new(id)
        .relative()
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

// The native keyboard keeps marked text in its own composition buffer and the
// terminal shows a copy of it at the cursor. The program receives commits only.
// OX keeps no history of what was typed, except the end of the prompt in memory
// while the user has fixes for misspelled words turned on.
//
// Both keyboards ask how much text lies before the caret: Android to count the
// characters it deletes, iOS to decide whether a held Backspace has anything
// left to repeat for. This caret stands in the middle of that many characters.
const SURROUNDING_TEXT: usize = 128;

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
            .then(|| " ".repeat(SURROUNDING_TEXT * 2))
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: SURROUNDING_TEXT..SURROUNDING_TEXT,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.composing
            .as_ref()
            .map(|text| SURROUNDING_TEXT..SURROUNDING_TEXT + text.encode_utf16().count())
    }

    /// The keyboard accepts the composition as it stands.
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.composing.take() {
            self.set_composing(None);
            self.commit_text(&text, cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_composing((!text.is_empty()).then(|| text.to_owned()));
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.composing.is_some() {
            self.set_composing(None);
            cx.notify();
        }
        if cfg!(target_os = "android") && text.is_empty() {
            if let Some(range) = range {
                let backspaces = SURROUNDING_TEXT.saturating_sub(range.start);
                let deletes = range
                    .end
                    .saturating_sub(SURROUNDING_TEXT)
                    .min(SURROUNDING_TEXT);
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
                if !events.is_empty() && self.type_input(Input::KeySequence { events }) {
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
        let selecting = self.display.selecting();
        if selecting && !self.selecting {
            // Android's Java refuses calls from inside a render.
            cx.defer(|_| arcade::haptics::trigger(arcade::haptics::Haptic::Light));
        }
        self.selecting = selecting;
        self.suggests = crate::preferences::terminal_spelling();
        if !self.offers_fixes() {
            self.forget_typing();
        }
        self.check_spelling(cx);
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
                                        |terminal, _, window, cx| {
                                            terminal.answer_paste(true, window, cx);
                                        },
                                    )),
                                )
                                .child(button("terminal-cancel-paste", "Cancel").on_click(
                                    cx.listener(|terminal, _, window, cx| {
                                        terminal.answer_paste(false, window, cx);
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
            .children(self.find_bar(palette, cx))
            .children(self.font_bar(cx))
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
                    // Coming back from a dropped connection keeps the keys, and
                    // with them the keyboard, in place.
                    .when(running || self.resuming, |view| {
                        let view = view
                            .child(self.accessory_row(keyboard_up, palette, window, cx));
                        #[cfg(target_os = "android")]
                        let view = view.children(self.compose_row(palette, window, cx));
                        view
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
                            let (label, accessible) = terminal_touch::restart_label(
                                matches!(self.phase, Phase::Exited(_)),
                                self.session.is_some(),
                            );
                            row.child(
                                arcade::primary_keycap(
                                    button("terminal-reconnect", label),
                                    palette,
                                )
                                .accessibility_label(accessible)
                                .on_click(cx.listener(|terminal, _, window, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Medium);
                                    terminal.reconnect(window, cx);
                                })),
                            )
                        }),
                )
            })
            .when(self.menu_open, |view| view.child(self.menu(palette, cx)))
    }
}
