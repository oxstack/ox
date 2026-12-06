//! The reviewed host shell or native session, shown as a live terminal screen.
//!
//! This view only speaks the typed operator protocol the paired client already
//! opens for the web phone. The host authorizes the terminal, shows its explicit
//! command review and owns the PTY; the screen here is the host's last frame,
//! and input is a command line or a terminal key sent to that reviewed process.
use crate::{
    arcade::{self, Palette, Tone},
    remote,
};
use gpui::{
    AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, TextInputAction, Window, div, prelude::FluentBuilder, px,
    relative, rgb,
};
use gpui_component::{
    ActiveTheme as _,
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
};
use ox_desk_core::host_protocol::Scope;
use ox_host_web::{
    client::{Operator, PairedClient},
    terminal_protocol::{Event, OpenTerminal},
};
use std::{io, path::PathBuf, sync::Arc};

const TERMINAL_KEYS: [(&str, &str, &str, &str); 4] = [
    ("terminal-tab", "Tab", "Tab", "\t"),
    ("terminal-escape", "Esc", "Escape", "\x1b"),
    ("terminal-up", "↑", "Up arrow", "\x1b[A"),
    ("terminal-down", "↓", "Down arrow", "\x1b[B"),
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

/// One reviewed terminal on the paired host, bound to the selected target.
///
/// Dropping this view cancels its receive task and drops the operator socket,
/// which is how the host learns to reap the process after back or disconnect.
pub(crate) struct Terminal {
    client: PairedClient,
    request: OpenTerminal,
    context: String,
    command: Entity<InputState>,
    initial_command: Option<String>,
    editing_copy: bool,
    show_control_keys: bool,
    operator: Option<Arc<Operator>>,
    phase: Phase,
    review: Option<Review>,
    screen: String,
    echo: Option<bool>,
    application_cursor: bool,
    error: Option<String>,
    follow: bool,
    scroll: ScrollHandle,
    opening: Option<Task<()>>,
    pump: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Terminal {
    pub(crate) fn new(
        client: PairedClient,
        scope: Scope,
        thread: Option<String>,
        initial_command: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let context = format!("{} · {}", scope.project.display(), scope.route.label());
        let request = match thread {
            Some(thread) => OpenTerminal::NativeSession { scope, thread },
            None => OpenTerminal::Shell {
                project: scope.project,
            },
        };
        Self::with_request(client, request, context, initial_command, window, cx)
    }

    /// The reviewed host shell, with no project or runtime selected.
    ///
    /// This is the browser's `{"preset":"shell"}` request with the project
    /// omitted, so the host chooses its own folder and still shows the exact
    /// command and directory before anything runs.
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
        initial_command: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let command = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Command")
                .input_action(TextInputAction::Send)
                .masked(true)
        });
        let subscription =
            cx.subscribe_in(
                &command,
                window,
                |this, input, event, window, cx| match event {
                    InputEvent::Focus | InputEvent::Blur => {
                        crate::mobile::keyboard(event);
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.send_line(input, window, cx),
                    InputEvent::Change => {
                        if input.read(cx).value().is_empty() {
                            this.editing_copy = false;
                            this.sync_command_mask(window, cx);
                        }
                        cx.notify();
                    }
                },
            );
        let mut terminal = Self {
            client,
            request,
            context,
            command,
            initial_command,
            show_control_keys: false,
            editing_copy: false,
            operator: None,
            phase: Phase::Connecting,
            review: None,
            screen: String::new(),
            echo: None,
            application_cursor: false,
            error: None,
            follow: true,
            scroll: ScrollHandle::new(),
            opening: None,
            pump: None,
            _subscriptions: vec![subscription],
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
        self.echo = None;
        self.application_cursor = false;
        self.show_control_keys = false;
        self.clear_command(window, cx);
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
                // Reviewing the terminal starts the process. The copied
                // command stays in the input until the user sends it.
                if let Some(command) = self.initial_command.take()
                    && self.command.read(cx).value().is_empty()
                {
                    self.editing_copy = true;
                    self.command.update(cx, |input, cx| {
                        input.set_masked(false, window, cx);
                        input.set_value(command, window, cx);
                    });
                }
            }
            Event::Running { running: false } => {}
            Event::Screen {
                screen,
                echo,
                application_cursor,
                ..
            } => {
                self.screen = screen;
                self.application_cursor = application_cursor;
                self.follow |= self.scroll.max_offset().y + self.scroll.offset().y <= px(8.);
                if let Some(echo) = echo
                    && self.echo != Some(echo)
                {
                    self.echo = Some(echo);
                    self.sync_command_mask(window, cx);
                }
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

    fn sync_command_mask(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing_copy {
            return;
        }
        let can_echo = self.echo == Some(true);
        // A remote program can restore echo while the phone still has an
        // unsent secret. Keep the current mask until the field becomes empty.
        if !can_echo || self.command.read(cx).value().is_empty() {
            self.command
                .update(cx, |input, cx| input.set_masked(!can_echo, window, cx));
        }
    }

    fn clear_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing_copy = false;
        self.command
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.sync_command_mask(window, cx);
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

    fn send_line(
        &mut self,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.phase != Phase::Running {
            return;
        }
        let mut line = input.read(cx).value().to_string();
        line.push('\r');
        if self.send_keys(&line) {
            self.clear_command(window, cx);
        }
        cx.notify();
    }

    fn shortcut(&mut self, keys: &str, window: &mut Window, cx: &mut Context<Self>) {
        if keys == "\t" {
            // Complete the text already typed in the local input at the shell.
            let mut pending = self.command.read(cx).value().to_string();
            pending.push('\t');
            if self.send_keys(&pending) {
                self.clear_command(window, cx);
            }
        } else {
            let keys = match (self.application_cursor, keys) {
                (true, "\x1b[A") => "\x1bOA",
                (true, "\x1b[B") => "\x1bOB",
                _ => keys,
            };
            self.send_keys(keys);
        }
        cx.notify();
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

    fn interrupt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.phase != Phase::Running {
            return;
        }
        if self.send_keys("\x03") {
            // Ctrl+C cancels the shell's current line and its local draft.
            self.clear_command(window, cx);
        }
        cx.notify();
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

impl Render for Terminal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.follow {
            self.follow = false;
            self.scroll.scroll_to_bottom();
        }
        let palette = Palette::get(cx);
        let (status, danger) = self.status();
        let running = self.phase == Phase::Running;
        #[cfg(target_os = "ios")]
        let keyboard_visible = gpui_mobile::keyboard_height() > 0.0;
        #[cfg(target_os = "android")]
        let keyboard_visible = crate::android_ime::visible();
        let command_focus = self.command.read(cx).focus_handle(cx);
        let inline_dismiss = running && keyboard_visible && command_focus.is_focused(window);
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
                    div()
                        .id("terminal-screen")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .p(px(12.))
                        .rounded(px(arcade::CARD_RADIUS))
                        .bg(rgb(palette.nav))
                        .border_1()
                        .border_color(rgb(palette.line_strong))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(cx.theme().mono_font_size)
                        .text_color(rgb(palette.fg))
                        .role(gpui::Role::Terminal)
                        .aria_label("Terminal screen")
                        .child(self.screen_text(palette)),
                )
                .when(running && self.editing_copy, |view| {
                    view.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(div().text_sm().child("Copied command"))
                            .child(button("terminal-discard-copy", "Discard copy").on_click(
                                cx.listener(|terminal, _, window, cx| {
                                    terminal.clear_command(window, cx);
                                    cx.notify();
                                }),
                            )),
                    )
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div().flex_1().min_w_0().child(crate::keyboard_on_tap(
                                Input::new(&self.command)
                                    .aria_label(if self.editing_copy {
                                        "Copied command"
                                    } else {
                                        "Terminal command"
                                    })
                                    .disabled(!running),
                                command_focus,
                            )),
                        )
                        .when(inline_dismiss, |row| {
                            #[cfg(target_os = "android")]
                            let dismiss = button("terminal-hide-keyboard", "Done");
                            #[cfg(target_os = "ios")]
                            let dismiss = Button::new("terminal-hide-keyboard")
                                .min_w(px(arcade::TOUCH_TARGET))
                                .min_h(px(arcade::TOUCH_TARGET))
                                .icon(gpui_component::Icon::default().data(
                                    br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="3" width="20" height="13" rx="2"/><path d="M6 7h.01M10 7h.01M14 7h.01M18 7h.01M6 10h.01M10 10h.01M14 10h.01M18 10h.01M8 13h8m-8 6 4 2 4-2"/></svg>"#,
                                ));
                            row.child(
                                dismiss.ghost()
                                    .flex_shrink_0()
                                    .accessibility_label("Hide keyboard")
                                    .on_click(cx.listener(|_, _, window, cx| {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        crate::mobile::Mobile::dismiss_keyboard(window, cx);
                                        cx.notify();
                                    })),
                            )
                        })
                        .when(running, |row| {
                            row.child(
                                arcade::primary_keycap(button("terminal-send", "Send"), palette)
                                    .accessibility_label("Send the command line")
                                    .on_click(cx.listener(|terminal, _, window, cx| {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        let command = terminal.command.clone();
                                        terminal.send_line(&command, window, cx);
                                    })),
                            )
                        }),
                )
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
                                        .on_click(cx.listener(move |terminal, _, window, cx| {
                                            arcade::haptics::trigger(
                                                arcade::haptics::Haptic::Light,
                                            );
                                            terminal.shortcut(keys, window, cx);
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
                                        move |terminal, _, window, cx| {
                                            terminal.show_control_keys = false;
                                            terminal.shortcut(keys, window, cx);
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
                                        .on_click(cx.listener(|terminal, _, window, cx| {
                                            arcade::haptics::trigger(
                                                arcade::haptics::Haptic::Warning,
                                            );
                                            terminal.interrupt(window, cx);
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
