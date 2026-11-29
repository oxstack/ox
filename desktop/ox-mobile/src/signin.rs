use super::{Mobile, button, column, scroll};
use crate::remote;
use gpui::{
    AppContext as _, ClipboardItem, Context, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window,
    div, px,
};
use gpui_component::{ActiveTheme as _, Disableable as _, button::ButtonVariants as _, link::Link};
use ox_host_web::{
    client::Operator,
    terminal_protocol::{Event, codex_device_code, codex_device_url},
};
use std::{io, path::PathBuf, sync::Arc};

/// The host's saved ChatGPT account, read from the `ReadRows` snapshot.
#[derive(Default)]
pub(super) struct Account {
    loaded: bool,
    value: Option<String>,
    error: Option<String>,
}

pub(super) struct TerminalAccess {
    allowed: bool,
    device: Option<String>,
}

/// The stock ChatGPT device sign-in on a paired host.
///
/// The host owns the reviewed command, the PTY and the one-time code. This
/// value only mirrors the frames it sends: the screen text and the stock
/// device page stay in memory while the process runs and are discarded when
/// it exits, and nothing here is written to disk or to a log.
pub(super) struct ChatGptLogin {
    phase: LoginPhase,
    operator: Option<Arc<Operator>>,
    review: Option<(String, PathBuf)>,
    screen: String,
    device_url: Option<String>,
    device_code: Option<String>,
    summary: Option<String>,
    // The tasks are held only so dropping this value cancels them.
    _opening: Option<Task<()>>,
    _events: Option<Task<()>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoginPhase {
    Opening,
    WaitingForReview,
    Review,
    Starting,
    Running,
    Finished,
    Failed,
}

impl ChatGptLogin {
    fn opening() -> Self {
        Self {
            phase: LoginPhase::Opening,
            operator: None,
            review: None,
            screen: String::new(),
            device_url: None,
            device_code: None,
            summary: None,
            _opening: None,
            _events: None,
        }
    }

    /// Drop the terminal contents once the process has ended. The one-time
    /// code has no use after that and must not linger in the app.
    fn forget_output(&mut self) {
        self.screen.clear();
        self.device_url = None;
        self.device_code = None;
        self.operator = None;
    }
}

fn code_line(text: impl Into<SharedString>, family: SharedString) -> gpui::Div {
    div()
        .px_2()
        .py_1()
        .rounded_md()
        .font_family(family)
        .text_xs()
        .child(text.into())
}

/// Hand the stock sign-in page to the system browser. GPUI's own mobile
/// platform does not start an Android view intent, so use the app package on
/// Android and the UIKit path everywhere else.
fn open_stock_page(cx: &mut gpui::App, url: &str) {
    #[cfg(target_os = "android")]
    if gpui_mobile::packages::url_launcher::launch_url(url).is_ok_and(|opened| opened) {
        return;
    }
    cx.open_url(url);
}

impl Mobile {
    /// Read the host's saved ChatGPT account and this device's terminal grant
    /// together, so the sign-in screen can refuse before opening a socket.
    pub(super) fn refresh_sign_in_status(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let task = cx.background_spawn(async move { remote::sign_in_status(client) });
        self.status = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, _, cx| {
                app.account.loaded = true;
                match result {
                    Ok(status) => {
                        app.account.value = status.account;
                        app.account.error = status.account_error;
                        app.terminal = Some(TerminalAccess {
                            allowed: status.terminal,
                            device: status.device,
                        });
                    }
                    Err(error) => app.account.error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn refresh_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let task = cx.background_spawn(async move { remote::chatgpt_account(client) });
        self.status = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, _, cx| {
                app.account.loaded = true;
                match result {
                    Ok(account) => {
                        app.account.value = account;
                        app.account.error = None;
                    }
                    Err(error) => app.account.error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Open the reviewed Codex login. Nothing starts until the host's preview
    /// arrives and the operator answers it with an explicit Run.
    fn open_chatgpt_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.login.is_some() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.error = None;
        let task = cx.background_spawn(async move { remote::codex_login(client) });
        let mut login = ChatGptLogin::opening();
        login._opening = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| app.login_opened(result, window, cx));
        }));
        self.login = Some(login);
        cx.notify();
    }

    fn login_opened(
        &mut self,
        result: io::Result<Operator>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let operator = match result {
            Ok(operator) => Arc::new(operator),
            Err(error) => {
                if let Some(login) = self.login.as_mut() {
                    login.phase = LoginPhase::Failed;
                    login.summary = Some(error.to_string());
                }
                cx.notify();
                return;
            }
        };
        let Some(login) = self.login.as_mut() else {
            return;
        };
        login.phase = LoginPhase::WaitingForReview;
        login.operator = Some(operator.clone());
        let events = cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = operator.next().await {
                let ended = matches!(&event, Event::Exit { .. } | Event::Error { .. });
                if this
                    .update_in(cx, |app, window, cx| app.login_event(event, window, cx))
                    .is_err()
                {
                    return;
                }
                if ended {
                    return;
                }
            }
            let _ = this.update_in(cx, |app, window, cx| app.login_disconnected(window, cx));
        });
        if let Some(login) = self.login.as_mut() {
            login._events = Some(events);
        }
        cx.notify();
    }

    fn login_event(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        let ended = {
            let Some(login) = self.login.as_mut() else {
                return;
            };
            match event {
                Event::Review { review, cwd } => {
                    login.review = Some((review, cwd));
                    login.phase = LoginPhase::Review;
                    false
                }
                Event::Running { running: true } => {
                    if matches!(login.phase, LoginPhase::Review | LoginPhase::Starting) {
                        login.phase = LoginPhase::Running;
                    }
                    false
                }
                Event::Running { running: false } => false,
                Event::Screen {
                    screen, login_url, ..
                } => {
                    // The host's output stays in this view only. The app opens
                    // just the stock device page, never a URL it guesses at.
                    // Keep the page once seen: later frames may scroll it away.
                    let captured = login_url.as_deref().and_then(|line| codex_device_url(line));
                    if let Some(url) = captured.or_else(|| codex_device_url(&screen)) {
                        login.device_url = Some(url);
                    }
                    if login.device_url.is_some()
                        && let Some(code) = codex_device_code(&screen)
                    {
                        login.device_code = Some(code.to_owned());
                    }
                    login.screen = screen;
                    false
                }
                Event::Error { error } => {
                    login.forget_output();
                    login.phase = LoginPhase::Failed;
                    login.summary = Some(error);
                    true
                }
                Event::Exit { exit } => {
                    login.forget_output();
                    login.phase = LoginPhase::Finished;
                    login.summary = Some(match exit {
                        Some(code) => {
                            format!("The host's sign-in terminal exited with status {code}.")
                        }
                        None => "The host's sign-in terminal exited.".to_owned(),
                    });
                    true
                }
                Event::Unknown(_) => false,
            }
        };
        if ended {
            self.refresh_account(window, cx);
        }
        cx.notify();
    }

    fn login_disconnected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ended = {
            let Some(login) = self.login.as_mut() else {
                return;
            };
            if matches!(login.phase, LoginPhase::Finished | LoginPhase::Failed) {
                false
            } else {
                login.forget_output();
                login.phase = LoginPhase::Failed;
                login.summary =
                    Some("The host closed the sign-in terminal before it exited.".to_owned());
                true
            }
        };
        if ended {
            self.refresh_account(window, cx);
        }
        cx.notify();
    }

    fn run_chatgpt_login(&mut self, cx: &mut Context<Self>) {
        let Some(login) = self.login.as_mut() else {
            return;
        };
        let Some(operator) = login.operator.clone() else {
            return;
        };
        match operator.run() {
            Ok(()) => login.phase = LoginPhase::Starting,
            Err(error) => {
                login.forget_output();
                login.phase = LoginPhase::Failed;
                login.summary = Some(error.to_string());
            }
        }
        cx.notify();
    }

    fn cancel_chatgpt_login(&mut self, cx: &mut Context<Self>) {
        self.login = None;
        cx.notify();
    }

    pub(super) fn chatgpt_status(&self) -> String {
        if let Some(error) = &self.account.error {
            return error.clone();
        }
        if !self.account.loaded {
            return "Checking the host's ChatGPT account…".to_owned();
        }
        match self.account.value.as_deref() {
            Some("configured_keyring") => "Codex uses the host's system keyring.".to_owned(),
            Some(_) => "Signed in with ChatGPT on the host.".to_owned(),
            None => "Signed out on the host.".to_owned(),
        }
    }

    fn grant_command(&self) -> String {
        match self
            .terminal
            .as_ref()
            .and_then(|access| access.device.as_deref())
        {
            Some(device) => format!("ox host terminal {device} on"),
            None => "ox host terminal <device-id> on".to_owned(),
        }
    }
    /// One native Codex device sign-in: the host's reviewed command, an
    /// explicit Run, then the stock ChatGPT page and the one-time code its
    /// terminal printed. Claude, Antigravity and a general terminal follow in
    /// their own changes.
    pub(super) fn chatgpt_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let mut view = scroll("chatgpt-sign-in")
            .child(div().text_sm().child(self.chatgpt_status()))
            .child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child("Review the command to start Codex sign-in on the host."),
            )
            .child(div().text_xs().text_color(muted).child(
                "Device sign-in must be enabled in the ChatGPT account's security settings.",
            ));

        match &self.terminal {
            None => {
                view = view
                    .child(div().text_sm().child("Checking terminal access…"))
                    .child(button("check-terminal", "Check again").on_click(
                        cx.listener(|app, _, window, cx| app.refresh_sign_in_status(window, cx)),
                    ));
            }
            Some(access) if !access.allowed => {
                let grant = self.grant_command();
                let copy = grant.clone();
                view = view
                    .child(div().text_sm().child(
                        "Terminal access is off for this device. In OX Desktop, open Settings → Remote access and allow terminal access. On a headless host, run:",
                    ))
                    .child(code_line("ox host devices", mono.clone()))
                    .child(code_line(grant, mono.clone()))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                button("copy-terminal-grant", "Copy command").on_click(cx.listener(
                                    move |_, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy.clone(),
                                        ));
                                    },
                                )),
                            )
                            .child(
                                button("recheck-terminal", "Check again").on_click(cx.listener(
                                    |app, _, window, cx| app.refresh_sign_in_status(window, cx),
                                )),
                            ),
                    );
            }
            Some(_) => {
                view = view.child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child("Terminal access is allowed for this device."),
                );
            }
        }

        if self.login.is_none() {
            let allowed = self.terminal.as_ref().is_some_and(|access| access.allowed);
            view = view.child(
                button(
                    "start-chatgpt-login",
                    if allowed {
                        "Sign in on the host"
                    } else {
                        "Terminal access required"
                    },
                )
                .primary()
                .disabled(!allowed)
                .on_click(cx.listener(|app, _, window, cx| app.open_chatgpt_login(window, cx))),
            );
        }

        let Some(login) = self.login.as_ref() else {
            return view;
        };
        let state = match login.phase {
            LoginPhase::Opening | LoginPhase::WaitingForReview => {
                "Waiting for the host to review the command…"
            }
            LoginPhase::Review => "Review the command before it runs.",
            LoginPhase::Starting => "Starting the reviewed command on the host…",
            LoginPhase::Running => "Waiting for the browser sign-in to finish.",
            LoginPhase::Finished | LoginPhase::Failed => "The sign-in terminal has ended.",
        };
        let mut card = column()
            .p_2()
            .rounded_md()
            .bg(cx.theme().secondary)
            .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(state));
        if let Some((command, cwd)) = &login.review {
            card = card
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("The host will run:"),
                )
                .child(code_line(command.clone(), mono.clone()))
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(format!("Folder: {}", cwd.display())),
                );
        }
        if login.phase == LoginPhase::Review {
            card = card.child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button("run-chatgpt-login", "Run")
                            .primary()
                            .on_click(cx.listener(|app, _, _, cx| app.run_chatgpt_login(cx))),
                    )
                    .child(
                        button("cancel-chatgpt-login", "Cancel")
                            .on_click(cx.listener(|app, _, _, cx| app.cancel_chatgpt_login(cx))),
                    ),
            );
        }
        if login.device_code.is_none() && !login.screen.is_empty() {
            let screen = login
                .screen
                .lines()
                .map(str::trim_end)
                .collect::<Vec<_>>()
                .join("\n");
            card = card
                .child(div().text_xs().text_color(muted).child(
                    "At the sign-in page, enter the one-time code printed in this host output.",
                ))
                .child(
                    div()
                        .id("chatgpt-terminal")
                        .p_2()
                        .rounded_md()
                        .bg(cx.theme().background)
                        .max_h(px(320.))
                        .overflow_y_scroll()
                        .font_family(mono.clone())
                        .text_xs()
                        .child(screen),
                );
        }
        if let Some(code) = &login.device_code {
            let copy = code.clone();
            card = card
                .child(div().text_sm().child("One-time code"))
                .child(
                    div()
                        .font_family(mono.clone())
                        .text_xl()
                        .child(code.clone()),
                )
                .child(
                    button("copy-chatgpt-code", "Copy code").on_click(cx.listener(
                        move |_, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                        },
                    )),
                );
        }
        if let Some(url) = &login.device_url {
            let target = url.clone();
            card = card.child(
                Link::new("chatgpt-device-page")
                    .on_click(cx.listener(move |_, _, _, cx| open_stock_page(cx, &target)))
                    .child("Open ChatGPT sign-in"),
            );
        }
        if let Some(summary) = &login.summary {
            card = card.child(div().text_sm().child(summary.clone()));
        }
        if matches!(login.phase, LoginPhase::Finished | LoginPhase::Failed) {
            card = card.child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button("retry-chatgpt-login", "Sign in again")
                            .primary()
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.login = None;
                                app.open_chatgpt_login(window, cx);
                            })),
                    )
                    .child(
                        button("close-chatgpt-login", "Close")
                            .on_click(cx.listener(|app, _, _, cx| app.cancel_chatgpt_login(cx))),
                    ),
            );
        }
        view.child(card)
    }
}
