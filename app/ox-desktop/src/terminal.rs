//! A user-operated local PTY. No host protocol, conversation or telemetry uses its input/output.
use crate::appearance::Step;
#[path = "../../common/terminal_view.rs"]
mod display;
#[path = "../../common/terminal_input.rs"]
mod input;
mod remote;
#[path = "../../common/terminal_theme.rs"]
mod theme;
use ox_pty as pty;
pub(crate) use remote::{
    Panel as PairedPanel, Workspace, inline as inline_paired, inline_shell, open as open_remote,
    open_local as open_host_shell,
};

use crate::{
    appearance::Palette,
    kit::{DropdownMenu, button, col, row, small},
};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::menu::ContextMenuExt as _;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

pub use ox_pty::TerminalCommand;
type OnExit = Box<dyn FnOnce(Option<i32>, &mut App)>;
pub(crate) type RequestApproval = Box<dyn Fn(&mut App) -> Result<(), String>>;
pub(crate) struct Panel {
    inline: bool,
    request_approval: Option<RequestApproval>,
    awaiting_approval: bool,
    cancels_turn: bool,
    project: PathBuf,
    command: TerminalCommand,
    preview: String,
    shell: bool,
    prepare: Option<pty::Check>,
    on_exit: Option<OnExit>,
    focus: FocusHandle,
    screen: Option<Arc<Mutex<pty::Screen>>>,
    viewport: pty::ViewportState,
    viewport_seq: u64,
    pending_finds: VecDeque<(String, bool)>,
    find_running: bool,
    terminal: Option<pty::Terminal>,
    status: Option<String>,
    display: display::Display,
    pending_paste: Option<String>,
    scroll_remainder: f32,
    size: Option<pty::Size>,
    theme: Option<ox_host_web::terminal_protocol::ClientTheme>,
    /// Files held over the screen by a drag from another application.
    held_files: Option<Vec<PathBuf>>,
}

pub(crate) fn inline(
    project: PathBuf,
    mut command: TerminalCommand,
    request_approval: Option<RequestApproval>,
    cancels_turn: bool,
    cx: &mut App,
) -> Result<Entity<Panel>, String> {
    command.resolve()?;
    let preview = command.preview()?;
    Ok(cx.new(|cx| {
        let mut panel = Panel::new(
            project,
            command,
            preview,
            false,
            Box::new(|| Ok(())),
            None,
            true,
            cx,
        );
        panel.request_approval = request_approval;
        panel.cancels_turn = cancels_turn;
        panel
    }))
}

pub(crate) use ox_host_web::terminal_protocol::prompt_text;

#[derive(serde::Serialize)]
struct TerminalProbe<'a> {
    reviewing: bool,
    running: bool,
    exited: bool,
    status: Option<&'a str>,
    echo: Option<bool>,
}

const FONT: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "monospace"
};

fn terminal_font(display: &display::Display, _cx: &App) -> Font {
    let font = display.font(FONT);
    #[cfg(target_os = "linux")]
    if font.family.eq_ignore_ascii_case("monospace") {
        use gpui_component::ActiveTheme as _;
        use std::sync::OnceLock;
        static SYSTEM_MONOSPACE: OnceLock<Option<SharedString>> = OnceLock::new();
        // GPUI's Linux shaper loads concrete family names. Giving it the generic
        // alias selects the UI face and sizes every terminal cell to its wide M.
        let family = SYSTEM_MONOSPACE.get_or_init(|| {
            let fonts = font_kit::source::SystemSource::new()
                .select_family_by_name("monospace")
                .ok()?;
            Some(fonts.fonts().first()?.load().ok()?.family_name().into())
        });
        return Font {
            family: family
                .clone()
                .unwrap_or_else(|| _cx.theme().mono_font_family.clone()),
            ..font
        };
    }
    font
}

fn client_theme(palette: Palette) -> ox_host_web::terminal_protocol::ClientTheme {
    theme::terminal_theme(
        [
            palette.fg,
            palette.bg,
            palette.accent,
            palette.error,
            palette.success,
            palette.warning,
            palette.muted,
        ],
        palette.light,
    )
}

fn dimensions(viewport: Size<Pixels>, cells: Size<Pixels>) -> pty::Size {
    (
        f32::from(viewport.height / f32::from(cells.height)).clamp(2., 100.) as u16,
        f32::from(viewport.width / f32::from(cells.width)).clamp(8., 240.) as u16,
    )
}

fn measure_terminal(
    cells: Size<Pixels>,
    padding: Pixels,
    resize: impl FnOnce(pty::Size, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            let viewport = size(bounds.size.width - padding, bounds.size.height - padding);
            let desired = dimensions(viewport, cells);
            window.defer(cx, move |window, cx| resize(desired, window, cx));
        },
        |_, (), _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

fn terminal_metrics(
    display: &display::Display,
    p: Palette,
    window: &Window,
    cx: &App,
) -> (Font, Pixels, Size<Pixels>) {
    let font = terminal_font(display, cx);
    let font_size = display.font_size(p.text(Step::Ui));
    let cells = size(
        display::cell_advance(window, &font, font_size),
        font_size * 1.35,
    );
    (font, font_size, cells)
}

fn terminal_shortcut<V: 'static>(
    display: &mut display::Display,
    focus: &FocusHandle,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<V>,
) -> bool {
    let key = &event.keystroke;
    let m = key.modifiers;
    if (key.key == "f" && (m.platform || m.control && m.shift))
        || key.key == "escape" && display.search_open()
    {
        display.toggle_search(window, cx);
        if !display.search_open() {
            focus.focus(window, cx);
        }
    } else if let Some(delta) = display::Display::zoom_shortcut(event) {
        display.zoom(delta);
    } else {
        return false;
    }
    cx.notify();
    cx.stop_propagation();
    true
}

/// Enter in the Find field steps to the next match and Shift+Enter to the previous one.
/// With the screen focused, Enter belongs to the program.
fn find_key(
    display: &display::Display,
    screen: &FocusHandle,
    event: &KeyDownEvent,
    window: &Window,
) -> Option<DisplayAction> {
    (display.search_open() && event.keystroke.key == "enter" && !screen.is_focused(window))
        .then_some(DisplayAction::FindMatch(event.keystroke.modifiers.shift))
}

/// Dropped files as text for a shell prompt: quoted, separated by spaces, and without a
/// newline that would run something.
fn quoted_paths(paths: &[PathBuf]) -> Result<String, String> {
    let mut text = String::new();
    for path in paths {
        let quoted = path
            .to_str()
            .filter(|path| !path.chars().any(char::is_control))
            .and_then(|path| shlex::try_quote(path).ok())
            .ok_or_else(|| {
                format!(
                    "The name of {} cannot be typed at a prompt.",
                    path.display()
                )
            })?;
        text.push_str(&quoted);
        text.push(' ');
    }
    Ok(text)
}

/// The words a terminal shows for "Copy command output" without a selected line.
const COPY_NEEDS_LINE: &str = "Select a line in the output first.";
const OUTPUT_COPIED: &str = "Command output copied";
const OUTPUT_UNAVAILABLE: &str = "The command output could not be copied from this selection.";

/// Copy the selection and confirm it on the toolbar button named by `key`.
fn copy_selection(
    display: &display::Display,
    grid: Option<&ox_host_web::terminal_protocol::Grid>,
    key: &str,
    cx: &mut App,
) -> bool {
    let copied = display.copy(grid, cx);
    if copied {
        crate::kit::mark_copied(key, cx);
    }
    copied
}

/// Keep the primary selection in step with the terminal's, as other Linux terminals do.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn offer_primary(
    display: &display::Display,
    grid: Option<&ox_host_web::terminal_protocol::Grid>,
    cx: &App,
) {
    if let Some(text) = grid.and_then(|grid| display.selected_text(grid)) {
        cx.write_to_primary(ClipboardItem::new_string(text));
    }
}

fn screen_menu(
    menu: gpui_component::menu::PopupMenu,
    can_copy: bool,
    can_paste: bool,
    handle: impl Fn(DisplayAction, &mut Window, &mut App) + Clone + 'static,
) -> gpui_component::menu::PopupMenu {
    [
        ("Copy", DisplayAction::Copy, can_copy),
        ("Paste", DisplayAction::Paste, can_paste),
        ("Find", DisplayAction::Find, true),
        ("Copy command output", DisplayAction::CopyOutput, true),
    ]
    .into_iter()
    .fold(menu, |menu, (label, action, enabled)| {
        let handle = handle.clone();
        menu.item(
            crate::kit::menu_item(label)
                .disabled(!enabled)
                .on_click(move |_, w, cx| handle(action, w, cx)),
        )
    })
}

#[derive(Clone, Copy)]
enum DisplayAction {
    Copy,
    Paste,
    Find,
    Font,
    ApplyFont,
    Zoom(i8),
    FindMatch(bool),
    Prompt(bool),
    CopyOutput,
}

impl DisplayAction {
    fn apply<V: 'static>(
        self,
        display: &mut display::Display,
        focus: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        match self {
            Self::Find => {
                display.toggle_search(window, cx);
                if !display.search_open() {
                    focus.focus(window, cx);
                }
            }
            Self::Font => {
                display.toggle_font_field(window, cx);
                if display.font_field().is_none() {
                    focus.focus(window, cx);
                }
            }
            Self::ApplyFont => {
                display.apply_font(cx);
                focus.focus(window, cx);
            }
            Self::Zoom(delta) => display.zoom(delta),
            Self::Copy | Self::Paste | Self::FindMatch(_) | Self::Prompt(_) | Self::CopyOutput => {}
        }
        cx.notify();
    }
}

fn terminal_toolbar(
    p: Palette,
    display: &display::Display,
    (copy_key, can_copy): (&str, bool),
    can_paste: bool,
    trailing: Option<AnyElement>,
    handle: impl Fn(DisplayAction, &mut Window, &mut App) + Clone + 'static,
) -> impl IntoElement {
    let copy = handle.clone();
    let paste = handle.clone();
    let handle_font = handle.clone();
    let handle_search = handle.clone();
    let font_label = if display.font_field().is_some() {
        "Cancel font"
    } else {
        "Font…"
    };
    let find = handle.clone();
    col()
        .gap_1()
        .child(
            row()
                .flex_wrap()
                .gap_1()
                .child(crate::kit::toolbar_button(
                    p,
                    "terminal-copy-selection",
                    if crate::kit::copied_recently(copy_key) {
                        "Copied ✓"
                    } else {
                        "Copy"
                    },
                    can_copy,
                    move |_, w, cx| copy(DisplayAction::Copy, w, cx),
                ))
                .child(crate::kit::toolbar_button(
                    p,
                    "terminal-paste",
                    "Paste",
                    can_paste,
                    move |_, w, cx| paste(DisplayAction::Paste, w, cx),
                ))
                .child(crate::kit::toolbar_button(
                    p,
                    "terminal-find",
                    if display.search_open() {
                        "Close find"
                    } else {
                        "Find"
                    },
                    true,
                    move |_, w, cx| find(DisplayAction::Find, w, cx),
                ))
                .child(
                    crate::kit::toolbar_button(
                        p,
                        "terminal-display",
                        "Terminal actions ▾",
                        true,
                        |_, _, _| {},
                    )
                    .dropdown_menu(move |mut menu, _, _| {
                        for (label, action) in [
                            ("Copy command output", DisplayAction::CopyOutput),
                            ("Previous prompt", DisplayAction::Prompt(true)),
                            ("Next prompt", DisplayAction::Prompt(false)),
                            (font_label, DisplayAction::Font),
                            ("Zoom out", DisplayAction::Zoom(-1)),
                            ("Reset zoom", DisplayAction::Zoom(0)),
                            ("Zoom in", DisplayAction::Zoom(1)),
                        ] {
                            let handle = handle.clone();
                            menu = menu.item(
                                crate::kit::menu_item(label)
                                    .on_click(move |_, w, cx| handle(action, w, cx)),
                            );
                        }
                        menu
                    }),
                )
                .child(div().flex_1())
                .children(trailing),
        )
        .children(display.search_field().map(|field| {
            row().gap_1().child(field).children(
                [("Previous match", true), ("Next match", false)].map(|(label, backwards)| {
                    let handle = handle_search.clone();
                    button(p, label, label, false, true, move |_, w, cx| {
                        handle(DisplayAction::FindMatch(backwards), w, cx)
                    })
                }),
            )
        }))
        .children(display.font_field().map(|field| {
            col().gap_1().child(field).child(button(
                p,
                "terminal-apply-font",
                "Apply font",
                false,
                true,
                move |_, w, cx| handle_font(DisplayAction::ApplyFont, w, cx),
            ))
        }))
}

#[derive(Default)]
struct LocalPanels(Vec<WeakEntity<Panel>>);
impl Global for LocalPanels {}

pub(crate) fn has_live_panel(cx: &App) -> bool {
    cx.try_global::<LocalPanels>().is_some_and(|panels| {
        panels.0.iter().filter_map(WeakEntity::upgrade).any(|p| {
            let panel = p.read(cx);
            panel.is_running() || panel.prepare.is_some()
        })
    })
}

impl Panel {
    pub(crate) fn composer_excerpt(&self) -> Option<String> {
        self.display.composer_excerpt(self.viewport.grid()?)
    }
    #[allow(clippy::too_many_arguments)]
    fn new(
        project: PathBuf,
        command: TerminalCommand,
        preview: String,
        shell: bool,
        prepare: pty::Check,
        on_exit: Option<OnExit>,
        inline: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let weak = cx.weak_entity();
        let panels = cx.default_global::<LocalPanels>();
        panels.0.retain(|p| p.upgrade().is_some());
        panels.0.push(weak);
        cx.on_release(|s: &mut Panel, cx| {
            s.terminal.take();
            if let Some(callback) = s.on_exit.take() {
                callback(None, cx);
            }
        })
        .detach();
        Self {
            inline,
            request_approval: None,
            cancels_turn: false,
            awaiting_approval: false,
            project,
            command,
            preview,
            shell,
            prepare: Some(prepare),
            on_exit,
            focus: cx.focus_handle(),
            screen: None,
            viewport: pty::ViewportState::default(),
            viewport_seq: 0,
            pending_finds: VecDeque::new(),
            find_running: false,
            terminal: None,
            status: None,
            display: display::Display::default(),
            pending_paste: None,
            scroll_remainder: 0.,
            size: None,
            theme: None,
            held_files: None,
        }
    }

    pub(crate) fn is_running(&self) -> bool {
        self.terminal.is_some()
    }

    /// Whether the command is over. A review waiting for Run, and one waiting for the host
    /// to decline the original command, are not.
    pub(crate) fn is_finished(&self) -> bool {
        self.prepare.is_none() && !self.awaiting_approval && self.terminal.is_none()
    }

    /// The screen, which gets the keys a program reads.
    pub(crate) fn screen_focus(&self) -> &FocusHandle {
        &self.focus
    }

    pub(crate) fn inline_focus(&self) -> Option<FocusHandle> {
        self.is_running().then(|| self.focus.clone())
    }

    fn copy_key(&self) -> String {
        format!("terminal-selection:{:?}", self.focus)
    }

    fn probe(&self) -> TerminalProbe<'_> {
        TerminalProbe {
            reviewing: self.prepare.is_some(),
            running: self.is_running(),
            exited: self.prepare.is_none() && !self.is_running(),
            status: self.status.as_deref(),
            echo: self
                .screen
                .as_ref()
                .and_then(|screen| screen.lock().unwrap_or_else(|e| e.into_inner()).echo),
        }
    }

    fn request_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.awaiting_approval {
            return;
        }
        if let Some(request) = &self.request_approval {
            match request(cx) {
                Ok(()) => {
                    self.request_approval = None;
                    self.awaiting_approval = true;
                    self.status =
                        Some("Waiting for the host to decline the original command…".into());
                }
                Err(error) => self.status = Some(error),
            }
            cx.notify();
        } else {
            self.run(window, cx);
        }
    }

    pub(crate) fn finish_approval(
        &mut self,
        accepted: bool,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !std::mem::take(&mut self.awaiting_approval) {
            return;
        }
        if accepted {
            self.status = None;
            self.launch(focus, window, cx);
        } else {
            self.prepare = None;
            self.status =
                Some("The host did not confirm that it declined the original command.".into());
            cx.notify();
        }
    }

    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.launch(true, window, cx);
    }

    fn launch(&mut self, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prepare) = self.prepare.take() else {
            return;
        };
        let selection = client_theme(Palette::get(cx));
        let theme = pty::TerminalTheme {
            foreground: Some(selection.foreground),
            background: Some(selection.background),
            cursor: Some(selection.cursor),
            palette: Some(selection.palette()),
        };
        self.theme = Some(selection);
        match pty::Terminal::start_with_options(
            self.project.clone(),
            self.command.clone(),
            prepare,
            dimensions(
                window.viewport_size(),
                terminal_metrics(&self.display, Palette::get(cx), window, cx).2,
            ),
            pty::TerminalOptions {
                theme,
                interactive_shell: self.shell,
                ..Default::default()
            },
        ) {
            Ok((terminal, screen, updates)) => {
                if crate::platform::layout_probe::active() {
                    // Lets a window test type a password only once echo is off.
                    terminal.observe_echo();
                }
                self.terminal = Some(terminal);
                self.screen = Some(screen.clone());
                self.viewport = pty::ViewportState::default();
                self.viewport_seq = 0;
                self.pending_finds.clear();
                self.find_running = false;
                if focus {
                    self.focus.focus(window, cx);
                }
                let callback = self.on_exit.take();
                cx.spawn(async move |view, cx| {
                    while updates.recv_async().await.is_ok() {
                        // Drain coalesced notifications so a burst of PTY chunks
                        // does not queue stale wakeups after output settles.
                        while updates.try_recv().is_ok() {}
                        let outcome = screen
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .outcome
                            .clone();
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
        if matches!(action, DisplayAction::Copy) {
            self.refresh_viewport();
            copy_selection(&self.display, self.viewport.grid(), &self.copy_key(), cx);
            return;
        }
        if let Some(screen) = &self.screen {
            match action {
                DisplayAction::FindMatch(backwards) => {
                    if let Some(query) = self.display.query(cx) {
                        self.pending_finds.push_back((query.to_string(), backwards));
                        self.start_next_find(cx);
                    }
                }
                DisplayAction::Prompt(backwards) => {
                    let _ = screen
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .jump_prompt(backwards);
                }
                DisplayAction::CopyOutput => {
                    let output = self.display.selection_origin().map(|position| {
                        screen
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .command_output(position.row as u16, position.column as u16)
                    });
                    self.status = Some(
                        match output {
                            None => COPY_NEEDS_LINE,
                            Some(Ok(Some(text))) => {
                                cx.write_to_clipboard(ClipboardItem::new_string(text));
                                OUTPUT_COPIED
                            }
                            Some(_) => OUTPUT_UNAVAILABLE,
                        }
                        .into(),
                    );
                }
                _ => {}
            }
        }
        action.apply(&mut self.display, &self.focus, window, cx);
    }

    /// Run queued scrollback searches strictly one at a time in submission
    /// order so background tasks cannot reorder `find_history` viewport and
    /// search-cursor mutations.
    fn start_next_find(&mut self, cx: &mut Context<Self>) {
        if self.find_running {
            return;
        }
        let Some(screen) = self.screen.as_ref().map(Arc::clone) else {
            self.pending_finds.clear();
            return;
        };
        let Some((query, backwards)) = self.pending_finds.pop_front() else {
            return;
        };
        self.find_running = true;
        let task_screen = Arc::clone(&screen);
        let task = cx.background_spawn(async move {
            task_screen
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .find_history(&query, backwards)
                .unwrap_or(false)
        });
        cx.spawn(async move |view, cx| {
            let found = task.await;
            let _ = view.update(cx, |s, cx| {
                if !s
                    .screen
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &screen))
                {
                    return;
                }
                s.find_running = false;
                if s.pending_finds.is_empty() {
                    s.status = (!found).then(|| "No match in scrollback.".into());
                }
                cx.notify();
                s.start_next_find(cx);
            });
        })
        .detach();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if terminal_shortcut(&mut self.display, &self.focus, event, window, cx) {
            return;
        }
        if display::Display::copy_shortcut(event) {
            self.display_action(DisplayAction::Copy, window, cx);
            cx.stop_propagation();
            return;
        }
        if !self.focus.is_focused(window) {
            return;
        }
        let behavior = cx.global::<crate::preferences::behavior::Active>().0;
        let (Some(_), Some(screen)) = (&self.terminal, &self.screen) else {
            return;
        };
        match input::key(event, behavior.terminal_option_as_alt, false, false) {
            input::Input::Paste => self.paste_clipboard(cx),
            input::Input::Key(key) => {
                let bytes =
                    screen
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .encode_key(pty::KeyEvent {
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

    fn refresh_viewport(&mut self) {
        let Some(screen) = &self.screen else {
            return;
        };
        let mut screen = screen.lock().unwrap_or_else(|e| e.into_inner());
        let full = self.viewport.grid().is_none();
        if let Ok(update) = screen.viewport_update(full) {
            let next_seq = self.viewport_seq.saturating_add(1);
            if self.viewport.apply(next_seq, update).is_some() {
                self.viewport_seq = next_seq;
                return;
            }
            if !full
                && let Ok(full_update) = screen.viewport_update(true)
                && self.viewport.apply(next_seq, full_update).is_some()
            {
                self.viewport_seq = next_seq;
            }
        }
    }

    fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = input::clipboard(cx) {
            self.paste_text(text, cx);
        }
    }

    fn paste_text(&mut self, text: String, cx: &mut Context<Self>) {
        let (Some(_), Some(screen)) = (&self.terminal, &self.screen) else {
            return;
        };
        let behavior = cx.global::<crate::preferences::behavior::Active>().0;
        let bracketed = screen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .input_modes()
            .bracketed_paste;
        if input::confirm_paste(behavior.terminal_confirm_multiline_paste, bracketed, &text) {
            self.pending_paste = Some(text);
            cx.notify();
        } else {
            self.pending_paste = None;
            self.paste(&text, cx);
        }
    }

    fn paste(&mut self, text: &str, cx: &mut Context<Self>) {
        let Some(screen) = &self.screen else { return };
        let bytes = screen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .input_modes()
            .encode_paste(text);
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
            self.display.clear_selection();
            let _ = screen
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .scroll_to_bottom();
            self.scroll_remainder = 0.;
        } else {
            self.status = Some("Terminal input is full. Try again.".into());
        }
        cx.notify();
    }
}

impl crate::kit::file_drop::FileDrop for Panel {
    fn held_files(&mut self) -> &mut Option<Vec<PathBuf>> {
        &mut self.held_files
    }

    fn takes_files_at(&self, _: Point<Pixels>) -> bool {
        self.is_running()
    }

    fn drop_files(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        match quoted_paths(&paths) {
            Ok(text) => self.paste(&text, cx),
            Err(error) => self.status = Some(error),
        }
        self.focus.focus(window, cx);
    }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.inline {
            crate::platform::layout_probe::embedded_state(window, "inline_terminal", || {
                self.probe()
            });
        } else {
            crate::platform::layout_probe::begin_frame(window, "OX Terminal", || self.probe());
        }
        let p = Palette::get(cx);
        let palette = client_theme(p);
        if self.theme != Some(palette)
            && let Some(screen) = &self.screen
        {
            let theme = pty::TerminalTheme {
                foreground: Some(palette.foreground),
                background: Some(palette.background),
                cursor: Some(palette.cursor),
                palette: Some(palette.palette()),
            };
            if screen
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_theme(&theme)
                .is_ok()
            {
                self.theme = Some(palette);
            }
        }
        let mut body = col()
            .id("terminal-panel")
            .size_full()
            .bg(rgb(p.bg))
            .text_color(rgb(p.fg))
            .overflow_hidden();
        if self.screen.is_some() {
            let (font, font_size, cells) = terminal_metrics(&self.display, p, window, cx);
            self.refresh_viewport();
            let header = if self.inline {
                if let Some(status) = self.status.clone() {
                    crate::kit::banner_tone_dismiss(
                        p,
                        "inline-terminal-status",
                        "inline-terminal-status-dismiss",
                        p.accent,
                        status,
                        cx.listener(|s, _, _, cx| {
                            s.status = None;
                            cx.notify();
                        }),
                    )
                    .into_any_element()
                } else {
                    small(p, self.project.display().to_string())
                        .px_3()
                        .py_1()
                        .into_any_element()
                }
            } else {
                let status = self
                    .status
                    .clone()
                    .unwrap_or_else(|| self.project.display().to_string());
                crate::chrome::secondary_titlebar(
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
                )
                .into_any_element()
            };
            let entity = cx.entity();
            let can_copy = self
                .viewport
                .grid()
                .is_some_and(|grid| self.display.selected_text(grid).is_some());
            let can_paste = self.terminal.is_some();
            let menu_owner = entity.clone();
            let copy_key = self.copy_key();
            let toolbar = terminal_toolbar(
                p,
                &self.display,
                (&copy_key, can_copy),
                self.terminal.is_some(),
                None,
                move |action, w, cx| {
                    entity.update(cx, |s, cx| s.display_action(action, w, cx));
                },
            );
            let resize = cx.entity().downgrade();
            body = body
                .capture_key_down(cx.listener(|s, event: &KeyDownEvent, w, cx| {
                    if s.display.search_open() && event.keystroke.key == "escape" {
                        terminal_shortcut(&mut s.display, &s.focus, event, w, cx);
                    } else if let Some(action) = find_key(&s.display, &s.focus, event, w) {
                        s.display_action(action, w, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(header)
                .child(div().px_3().child(toolbar))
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
                    crate::kit::file_drop::target(col().id("terminal-grid"), cx)
                        .role(Role::Terminal)
                        .aria_label("Terminal screen")
                        .track_focus(&self.focus)
                        .p(px(12.))
                        .flex_1()
                        .overflow_hidden()
                        .when(self.held_files.is_some(), |grid| {
                            grid.border_1().border_color(rgb(p.accent))
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|s, _, w, cx| s.focus.focus(w, cx)),
                        )
                        .map(|grid| {
                            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                            let grid = grid
                                .capture_any_mouse_up(cx.listener(|s, e: &MouseUpEvent, _, cx| {
                                    if e.button == MouseButton::Left {
                                        offer_primary(&s.display, s.viewport.grid(), cx);
                                    }
                                }))
                                .on_mouse_down(
                                    MouseButton::Middle,
                                    cx.listener(|s, _, w, cx| {
                                        s.focus.focus(w, cx);
                                        if let Some(text) =
                                            cx.read_from_primary().and_then(|item| item.text())
                                        {
                                            s.paste_text(text, cx);
                                        }
                                    }),
                                );
                            grid
                        })
                        .on_scroll(cx.listener(move |s, e: &ScrollEvent, _, cx| {
                            if let Some(screen) = &s.screen {
                                s.scroll_remainder -=
                                    f32::from(e.delta.pixel_delta(cells.height).y)
                                        / f32::from(cells.height);
                                let rows = s.scroll_remainder.trunc() as isize;
                                if rows == 0 {
                                    return;
                                }
                                let mut screen = screen.lock().unwrap_or_else(|e| e.into_inner());
                                let (height, width) = screen.size();
                                let position = pty::MousePosition {
                                    x: f32::from(width / 2),
                                    y: f32::from(height / 2),
                                    cell_size: [1, 1],
                                };
                                match screen.route_scroll(
                                    rows.clamp(-100, 100),
                                    position,
                                    pty::MouseModifiers::default(),
                                ) {
                                    Ok(pty::ScrollOutcome::Viewport) => {}
                                    Ok(pty::ScrollOutcome::Input(bytes)) => {
                                        if let Some(terminal) = &s.terminal {
                                            terminal.send(bytes);
                                        }
                                    }
                                    Err(_) => return,
                                }
                                {
                                    s.scroll_remainder -= rows.clamp(-100, 100) as f32;
                                    s.display.clear_selection();
                                    cx.notify();
                                }
                            }
                        }))
                        .capture_key_down(cx.listener(Self::key))
                        .child(measure_terminal(cells, px(24.), move |desired, _, cx| {
                            let _ = resize.update(cx, |s, _| {
                                if s.size != Some(desired)
                                    && let Some(tty) = &s.terminal
                                {
                                    tty.resize(desired);
                                    s.size = Some(desired);
                                }
                            });
                        }))
                        .children(self.viewport.grid().map(|grid| {
                            self.display.view(
                                grid,
                                [p.fg, p.bg, p.accent],
                                font,
                                font_size,
                                cells,
                                p.motion,
                                cx,
                            )
                        }))
                        .context_menu(move |menu, _, _| {
                            let entity = menu_owner.clone();
                            screen_menu(menu, can_copy, can_paste, move |action, w, cx| {
                                entity.update(cx, |s, cx| s.display_action(action, w, cx));
                            })
                        }),
                );
        } else if self.prepare.is_some() {
            let preview = self.preview.clone();
            let copy_command = format!("terminal-command:{:?}", self.focus);
            body = body
                .when(!self.inline, |body| {
                    body.child(crate::chrome::secondary_titlebar(
                        p,
                        "terminal-review-titlebar",
                        "OX Terminal",
                        None,
                        window,
                        cx,
                    ))
                })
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
                                .font_family(terminal_font(&self.display, cx).family)
                                .child(self.preview.clone()),
                        )
                        .children(self.status.clone())
                        .child(
                            row()
                                .gap_2()
                                .child(button(
                                    p,
                                    "terminal-run",
                                    if self.cancels_turn {
                                        "Cancel turn and run"
                                    } else {
                                        "Run"
                                    },
                                    true,
                                    self.prepare.is_some() && !self.awaiting_approval,
                                    cx.listener(|s, _, w, cx| s.request_run(w, cx)),
                                ))
                                .child(button(
                                    p,
                                    "terminal-copy",
                                    if crate::kit::copied_recently(&copy_command) {
                                        "Copied ✓"
                                    } else {
                                        "Copy command"
                                    },
                                    false,
                                    true,
                                    move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            preview.clone(),
                                        ));
                                        crate::kit::mark_copied(copy_command.clone(), cx);
                                    },
                                ))
                                .when(!self.inline, |row| {
                                    row.child(button(
                                        p,
                                        "terminal-cancel",
                                        "Cancel",
                                        false,
                                        true,
                                        |_, w, _| w.remove_window(),
                                    ))
                                }),
                        ),
                );
        } else if self.inline {
            if let Some(status) = self.status.clone() {
                body = body.child(crate::kit::banner_tone_dismiss(
                    p,
                    "inline-terminal-closed-status",
                    "inline-terminal-closed-status-dismiss",
                    p.accent,
                    status,
                    cx.listener(|s, _, _, cx| {
                        s.status = None;
                        cx.notify();
                    }),
                ));
            } else {
                body = body.child(small(p, "Terminal closed").p_3());
            }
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

#[cfg(test)]
mod tests {
    use super::quoted_paths;
    use std::path::PathBuf;

    #[test]
    fn dropped_files_arrive_quoted_and_never_run() {
        let paths = ["/work/a.txt", "/work/two words; rm -rf x", "/work/it's"].map(PathBuf::from);
        let text = quoted_paths(&paths).unwrap();
        assert!(text.ends_with(' ') && !text.contains('\n'));
        assert_eq!(
            shlex::split(&text).unwrap(),
            ["/work/a.txt", "/work/two words; rm -rf x", "/work/it's"]
        );
        // A newline in a name would press Enter in a shell without bracketed paste.
        assert!(quoted_paths(&[PathBuf::from("/work/a\nb")]).is_err());
    }
}
