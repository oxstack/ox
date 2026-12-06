//! A live shell or reviewed native session on the paired host.
use crate::{
    arcade::{self, Palette, Tone},
    remote,
};
use gpui::{
    AppContext as _, Bounds, Context, ElementInputHandler, EntityInputHandler, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Pixels, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    TextInputAction, TextInputConfiguration, UTF16Selection, Window, canvas, div,
    prelude::FluentBuilder, px, relative, rgb,
};
use gpui_component::{
    ActiveTheme as _,
    button::{Button, ButtonVariants as _},
};
use ox_desk_core::host_protocol::Scope;
use ox_host_web::{
    client::{Operator, PairedClient},
    terminal_protocol::{Event, OpenTerminal, key_text, normalize_keyboard_text},
};
use std::{io, ops::Range, path::PathBuf, sync::Arc};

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
}

/// One terminal on the paired host, bound to the selected target.
///
/// Dropping this view cancels its receive task and drops the operator socket,
/// which is how the host learns to reap the process after back or disconnect.
pub(crate) struct Terminal {
    client: PairedClient,
    request: OpenTerminal,
    context: String,
    focus: FocusHandle,
    copied_command: Option<Review>,
    show_control_keys: bool,
    operator: Option<Arc<Operator>>,
    phase: Phase,
    review: Option<Review>,
    screen: String,
    application_cursor: bool,
    error: Option<String>,
    follow: bool,
    scroll: ScrollHandle,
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
        });
        let request = OpenTerminal::NativeSession { scope, thread };
        Self::with_request(client, request, context, copied_command, window, cx)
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
        let blur = cx.on_focus_out(&focus, window, |_, _, _, cx| {
            gpui_mobile::hide_keyboard();
            cx.notify();
        });
        let mut terminal = Self {
            client,
            request,
            context,
            focus,
            copied_command,
            show_control_keys: false,
            operator: None,
            phase: Phase::Connecting,
            review: None,
            screen: String::new(),
            application_cursor: false,
            error: None,
            follow: true,
            scroll: ScrollHandle::new(),
            opening: None,
            pump: None,
            _blur: blur,
        };
        terminal.open(window, cx);
        terminal
    }

    pub(crate) fn title(&self) -> &'static str {
        match self.request {
            OpenTerminal::NativeSession { .. } => "Session terminal",
            OpenTerminal::HostShell => "Host terminal",
            _ => "Project terminal",
        }
    }

    /// Open (or re-open) the operator socket for the exact reviewed target.
    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.opening = None;
        self.pump = None;
        self.operator = None;
        self.review = None;
        self.screen.clear();
        self.application_cursor = false;
        self.show_control_keys = false;
        self.error = None;
        self.phase = Phase::Connecting;
        self.follow = true;
        let client = self.client.clone();
        let request = self.request.clone();
        let executor = cx.background_executor().clone();
        let authentication = crate::device_auth::Protection::Terminal
            .required()
            .then(|| crate::device_auth::authenticate(crate::device_auth::Reason::OpenTerminal));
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
            let result = executor
                .spawn(async move { remote::operator(client, request) })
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
            Event::Review { review, cwd } => {
                self.review = Some(Review {
                    command: review,
                    cwd,
                });
                self.phase = Phase::Review;
            }
            Event::Running { running: true } => {
                self.review = None;
                self.phase = Phase::Running;
                self.focus.focus(window, cx);
            }
            Event::Running { running: false } => {}
            Event::Screen {
                screen,
                application_cursor,
                ..
            } => {
                self.screen = screen;
                self.application_cursor = application_cursor;
                self.follow |= self.scroll.max_offset().y + self.scroll.offset().y <= px(8.);
            }
            Event::Error { error } => {
                self.error = Some(error);
                self.operator = None;
                self.phase = Phase::Failed;
                window.blur(cx);
            }
            Event::Exit { exit } => {
                self.operator = None;
                self.phase = Phase::Exited(exit);
                window.blur(cx);
            }
            Event::Unknown(_) => {}
        }
        cx.notify();
    }

    /// The host closed the socket without an exit or error frame.
    fn ended(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.operator = None;
        window.blur(cx);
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

    fn shortcut(&mut self, keys: &str, cx: &mut Context<Self>) {
        self.send_keys(keys);
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let modifiers = key.modifiers;
        let text = if key.key == "v" && (modifiers.platform || modifiers.control && modifiers.shift)
        {
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .map(|text| text.replace('\x1b', ""))
        } else {
            key_text(
                &key.key,
                key.key_char.as_deref(),
                modifiers.control,
                modifiers.alt,
                modifiers.shift,
                modifiers.platform,
                self.application_cursor,
            )
        };
        if let Some(text) = text {
            self.commit_text(&text, cx);
            cx.stop_propagation();
        }
    }

    fn commit_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if !text.is_empty() {
            self.send_keys(&normalize_keyboard_text(text));
            cx.notify();
        }
    }

    fn screen_text(&self, palette: Palette) -> gpui::AnyElement {
        let (ranges, urls): (Vec<_>, Vec<_>) =
            ox_host_web::terminal_protocol::web_links(&self.screen)
                .into_iter()
                .unzip();
        let text = gpui::StyledText::new(self.screen.clone()).with_highlights(
            ranges.iter().cloned().map(|range| {
                (
                    range,
                    gpui::HighlightStyle {
                        color: Some(rgb(palette.accent).into()),
                        underline: Some(gpui::UnderlineStyle {
                            thickness: px(1.),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )
            }),
        );
        if urls.is_empty() {
            return text.into_any_element();
        }
        gpui::InteractiveText::new("terminal-links", text)
            .on_click(ranges, move |index, _, cx| {
                cx.open_url(urls[index].as_str())
            })
            .into_any_element()
    }

    fn send_keys(&mut self, keys: &str) -> bool {
        if self.phase != Phase::Running {
            return false;
        }
        let Some(operator) = &self.operator else {
            return false;
        };
        self.error = operator.keys(keys).err().map(|error| error.to_string());
        self.error.is_none()
    }

    /// Drop the socket without leaving the screen, so the host reaps the shell.
    fn disconnect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.blur(cx);
        self.opening = None;
        self.pump = None;
        self.operator = None;
        self.review = None;
        self.phase = Phase::Closed;
        cx.notify();
    }

    fn reconnect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open(window, cx);
    }

    fn status(&self) -> (SharedString, bool) {
        match self.phase {
            Phase::Connecting => ("Verifying terminal access…".into(), false),
            Phase::Review => ("Review before running.".into(), false),
            Phase::Starting => ("Starting…".into(), false),
            Phase::Running => ("Connected".into(), false),
            Phase::Exited(Some(code)) => {
                (format!("Process exited with status {code}.").into(), false)
            }
            Phase::Exited(None) => ("Process exited.".into(), false),
            Phase::Failed => ("The terminal could not start.".into(), true),
            Phase::Closed => (
                "Terminal disconnected. Reconnect to open a new one.".into(),
                true,
            ),
        }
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
                            if let Some(review) = &terminal.copied_command
                                && terminal.send_keys(&review.command)
                            {
                                terminal.copied_command = None;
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
                        terminal.focus.focus(window, cx);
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
                let deletes = range.end.saturating_sub(ANDROID_SURROUNDING_TEXT);
                if backspaces + deletes > 0 {
                    self.shortcut(
                        &("\x7f".repeat(backspaces) + &"\x1b[3~".repeat(deletes)),
                        cx,
                    );
                }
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
        &self,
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
        if self.follow {
            self.follow = false;
            self.scroll.scroll_to_bottom();
        }
        let palette = Palette::get(cx);
        let (status, danger) = self.status();
        let running = self.phase == Phase::Running;
        let reconnect = matches!(self.phase, Phase::Exited(_) | Phase::Failed | Phase::Closed);
        let active = !reconnect;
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
                                .child(self.context.clone()),
                        )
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
            .when_some(self.error.clone(), |view, error| {
                view.child(arcade::banner(palette, Tone::Error, "ERROR", error, cx))
            })
            .when_some(review, |view, review| {
                view.child(
                    self.review_card(review, cx)
                        .id("terminal-review")
                        .max_h(relative(0.75))
                        .overflow_y_scroll(),
                )
            })
            .when(!reviewing, |view| {
                view.child(
                    arcade::mono_well(palette, cx)
                        .id("terminal-screen")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .text_color(rgb(palette.fg))
                        .role(gpui::Role::Terminal)
                        .aria_label("Terminal screen")
                        .child(self.screen_text(palette)),
                )
                .when_some(
                    self.copied_command.clone().filter(|_| running),
                    |view, command| view.child(self.copied_command_review(command, palette, cx)),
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
                                            if let Some(text) = key_text(
                                                keys,
                                                None,
                                                false,
                                                false,
                                                false,
                                                false,
                                                terminal.application_cursor,
                                            ) {
                                                terminal.shortcut(&text, cx);
                                            }
                                        }))
                                }))
                                .child(
                                    button("terminal-control", "Ctrl")
                                        .min_w(px(arcade::TOUCH_TARGET))
                                        .accessibility_label("Show Control key shortcuts")
                                        .on_click(cx.listener(|terminal, _, _, cx| {
                                            terminal.show_control_keys =
                                                !terminal.show_control_keys;
                                            cx.notify();
                                        })),
                                )
                                .flex_shrink_0(),
                        )
                    })
                    .when(running && self.show_control_keys, |view| {
                        view.child(
                            div().flex().flex_wrap().gap_1().children(
                                [
                                    ("terminal-ctrl-a", "Ctrl+A", "\x01"),
                                    ("terminal-ctrl-d", "Ctrl+D", "\x04"),
                                    ("terminal-ctrl-e", "Ctrl+E", "\x05"),
                                    ("terminal-ctrl-l", "Ctrl+L", "\x0c"),
                                    ("terminal-ctrl-r", "Ctrl+R", "\x12"),
                                ]
                                .map(|(id, label, keys)| {
                                    button(id, label).on_click(cx.listener(
                                        move |terminal, _, _, cx| {
                                            terminal.show_control_keys = false;
                                            terminal.shortcut(keys, cx);
                                        },
                                    ))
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
                                    arcade::primary_keycap(button("terminal-run", "Run"), palette)
                                        .accessibility_label("Run the reviewed command")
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
                                            terminal.shortcut("\x03", cx);
                                        })),
                                )
                            })
                            .when(active, |row| {
                                row.child(
                                    button("terminal-disconnect", "Close")
                                        .accessibility_label(
                                            "Close the socket and end the terminal",
                                        )
                                        .on_click(cx.listener(|terminal, _, window, cx| {
                                            arcade::haptics::trigger(
                                                arcade::haptics::Haptic::Warning,
                                            );
                                            terminal.disconnect(window, cx);
                                        })),
                                )
                            })
                            .when(reconnect, |row| {
                                row.child(
                                    arcade::primary_keycap(
                                        button("terminal-reconnect", "Reconnect"),
                                        palette,
                                    )
                                    .accessibility_label("Open a new terminal on this host")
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
