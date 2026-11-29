use super::{Mobile, button, column, scroll};
use crate::{keyboard_on_tap, remote, signin_policy::SignInRuntime};
use gpui::{
    AppContext as _, ClipboardItem, Context, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, px,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _,
    button::ButtonVariants as _,
    input::{Input, InputEvent, InputState},
    link::Link,
};
use ox_host_web::{
    client::Operator,
    terminal_protocol::{Event, codex_device_code},
};
use std::{io, path::PathBuf, sync::Arc};

/// The host's saved agent accounts, read from the `ReadRows` snapshot.
#[derive(Default)]
pub(super) struct Account {
    loaded: bool,
    value: Option<String>,
    claude: bool,
    error: Option<String>,
}

pub(super) struct TerminalAccess {
    allowed: bool,
    device: Option<String>,
}

/// One reviewed stock subscription sign-in on a paired host.
///
/// The host owns the reviewed command, the PTY and any one-time code. This
/// value only mirrors the frames it sends: the screen text, the sign-in page
/// and a pasted code stay in memory while the process runs and are discarded
/// when it exits. Nothing here is written to disk or to a log.
pub(super) struct SubscriptionLogin {
    runtime: SignInRuntime,
    phase: LoginPhase,
    operator: Option<Arc<Operator>>,
    review: Option<(String, PathBuf)>,
    screen: String,
    sign_in_url: Option<String>,
    device_code: Option<String>,
    code: Option<Entity<InputState>>,
    code_error: Option<String>,
    summary: Option<String>,
    // The tasks and the input subscription are held only so dropping this
    // value cancels them.
    _code_events: Option<Subscription>,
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

impl SubscriptionLogin {
    fn opening(runtime: SignInRuntime, window: &mut Window, cx: &mut Context<Mobile>) -> Self {
        let mut login = Self {
            runtime,
            phase: LoginPhase::Opening,
            operator: None,
            review: None,
            screen: String::new(),
            sign_in_url: None,
            device_code: None,
            code: None,
            code_error: None,
            summary: None,
            _code_events: None,
            _opening: None,
            _events: None,
        };
        if runtime.asks_for_code() {
            // The prompt may echo nothing; keep the typed value masked in the
            // app as well. The field is dropped or cleared when the view leaves.
            let placeholder = match runtime {
                SignInRuntime::Antigravity => "Code Google shows",
                SignInRuntime::Claude | SignInRuntime::ChatGpt => {
                    "Code or redirect URL Claude Code shows"
                }
            };
            let code = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .masked(true)
            });
            login._code_events = Some(cx.subscribe_in(&code, window, |app, _, event, _, cx| {
                super::keyboard(event);
                if matches!(event, InputEvent::Change)
                    && let Some(login) = app.login.as_mut()
                {
                    login.code_error = None;
                }
                cx.notify();
            }));
            login.code = Some(code);
        }
        login
    }

    /// Drop the terminal contents once the process has ended. The page and a
    /// pasted code have no use after that and must not linger in the app.
    fn forget_output(&mut self, window: &mut Window, cx: &mut Context<Mobile>) {
        self.screen.clear();
        self.sign_in_url = None;
        self.device_code = None;
        self.code_error = None;
        self.operator = None;
        if let Some(code) = &self.code {
            code.update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    /// Keep the first official page the terminal showed. Later frames may
    /// scroll it away, and the host may hand over the complete line before
    /// terminal wrapping split it on screen. Antigravity accepts only that
    /// host-captured line; its screen text is never parsed for a URL.
    fn capture_url(&mut self, host_line: Option<&str>, screen: &str) {
        if let Some(url) = self
            .runtime
            .sign_in_url(self.sign_in_url.is_some(), host_line, screen)
        {
            self.sign_in_url = Some(url);
        }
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
    /// Read the host's saved accounts and this device's terminal grant
    /// together, so a sign-in screen can refuse before opening a socket.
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
                        app.account.claude = status.claude;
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

    /// Read both saved accounts again after a sign-in terminal ends.
    fn refresh_accounts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let task = cx.background_spawn(async move { remote::saved_accounts(client) });
        self.status = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, _, cx| {
                app.account.loaded = true;
                match result {
                    Ok(accounts) => {
                        app.account.value = accounts.chatgpt;
                        app.account.claude = accounts.claude;
                        app.account.error = None;
                    }
                    Err(error) => app.account.error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Open the reviewed stock login. Nothing starts until the host's preview
    /// arrives and the operator answers it with an explicit Run.
    fn open_login(&mut self, runtime: SignInRuntime, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .login
            .as_ref()
            .is_some_and(|login| login.runtime == runtime)
        {
            return;
        }
        // Switching provider must not leave the previous host terminal running
        // behind the new screen.
        if self.login.is_some() {
            self.cancel_login(window, cx);
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.error = None;
        let request = runtime.request();
        let task = cx.background_spawn(async move { remote::login(client, request) });
        let mut login = SubscriptionLogin::opening(runtime, window, cx);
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
                    login.forget_output(window, cx);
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
                    // just the official page these parsers accept, never a URL
                    // it guesses at. Antigravity has no screen fallback and its
                    // raw screen is dropped because it may echo a pasted code.
                    login.capture_url(login_url.as_deref(), &screen);
                    if login.runtime == SignInRuntime::ChatGpt
                        && login.sign_in_url.is_some()
                        && let Some(code) = codex_device_code(&screen)
                    {
                        login.device_code = Some(code.to_owned());
                    }
                    if login.runtime.shows_terminal_output() {
                        login.screen = screen;
                    }
                    false
                }
                Event::Error { error } => {
                    login.forget_output(window, cx);
                    login.phase = LoginPhase::Failed;
                    login.summary = Some(error);
                    true
                }
                Event::Exit { exit } => {
                    login.forget_output(window, cx);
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
            self.refresh_accounts(window, cx);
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
                login.forget_output(window, cx);
                login.phase = LoginPhase::Failed;
                login.summary =
                    Some("The host closed the sign-in terminal before it exited.".to_owned());
                true
            }
        };
        if ended {
            self.refresh_accounts(window, cx);
        }
        cx.notify();
    }

    fn run_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(login) = self.login.as_mut() else {
            return;
        };
        let Some(operator) = login.operator.clone() else {
            return;
        };
        match operator.run() {
            Ok(()) => login.phase = LoginPhase::Starting,
            Err(error) => {
                login.forget_output(window, cx);
                login.phase = LoginPhase::Failed;
                login.summary = Some(error.to_string());
            }
        }
        cx.notify();
    }

    pub(super) fn cancel_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(login) = self.login.as_mut() {
            login.forget_output(window, cx);
        }
        self.login = None;
        cx.notify();
    }

    /// Send one pasted code to the stock prompt, then clear it. The value is
    /// not kept anywhere and the terminal frame is the only copy.
    fn send_login_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(login) = self.login.as_mut() else {
            return;
        };
        if !login.runtime.asks_for_code() || login.phase != LoginPhase::Running {
            return;
        }
        let Some(input) = login.code.clone() else {
            return;
        };
        let Some(operator) = login.operator.clone() else {
            return;
        };
        let value = input.read(cx).value().to_string();
        let Some(code) = login.runtime.auth_code(&value) else {
            login.code_error = Some(match login.runtime {
                SignInRuntime::Antigravity => "Paste the code Google shows.".to_owned(),
                SignInRuntime::Claude | SignInRuntime::ChatGpt => {
                    "Paste the code or redirect URL Claude Code shows.".to_owned()
                }
            });
            cx.notify();
            return;
        };
        let mut text = code.to_owned();
        text.push('\r');
        match operator.keys(&text) {
            Ok(()) => {
                login.code_error = None;
                input.update(cx, |input, cx| input.set_value("", window, cx));
            }
            Err(error) => login.code_error = Some(error.to_string()),
        }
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

    pub(super) fn claude_status(&self) -> String {
        if let Some(error) = &self.account.error {
            return error.clone();
        }
        if !self.account.loaded {
            return "Checking the host's Claude account…".to_owned();
        }
        if self.account.claude {
            "Signed in with Claude on the host.".to_owned()
        } else {
            "Signed out on the host.".to_owned()
        }
    }

    /// The host exposes no Antigravity account snapshot, so the app says only
    /// what it knows: Antigravity uses the Google account already signed in
    /// on the host.
    pub(super) fn antigravity_status(&self) -> String {
        "Uses the Google account signed in on the host.".to_owned()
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

    /// One native stock sign-in: the host's reviewed command, an explicit
    /// Run, then the official page the CLI printed. Claude Code may also ask
    /// for a pasted code, which arrives through a masked field that is
    /// cleared on send, back and restart.
    pub(super) fn chatgpt_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        self.login_screen(SignInRuntime::ChatGpt, cx)
    }

    pub(super) fn claude_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        self.login_screen(SignInRuntime::Claude, cx)
    }

    pub(super) fn antigravity_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        self.login_screen(SignInRuntime::Antigravity, cx)
    }

    fn login_screen(&self, runtime: SignInRuntime, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let (view_id, status, intro) = match runtime {
            SignInRuntime::ChatGpt => (
                "chatgpt-sign-in",
                self.chatgpt_status(),
                "Review the command to start Codex sign-in on the host.",
            ),
            SignInRuntime::Claude => (
                "claude-sign-in",
                self.claude_status(),
                "Review the command to start Claude Code sign-in on the host.",
            ),
            SignInRuntime::Antigravity => (
                "antigravity-sign-in",
                self.antigravity_status(),
                "Review the command to start Antigravity sign-in on the host.",
            ),
        };
        let mut view = scroll(view_id)
            .child(div().text_sm().child(status))
            .child(div().text_sm().text_color(muted).child(intro));
        if runtime == SignInRuntime::ChatGpt {
            view = view.child(div().text_xs().text_color(muted).child(
                "Device sign-in must be enabled in the ChatGPT account's security settings.",
            ));
        }
        if runtime == SignInRuntime::Antigravity {
            view = view.child(div().text_xs().text_color(muted).child(
                "The host prints Google's sign-in page and accepts the code Google gives you. This phone opens only the complete page the host captured.",
            ));
        }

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

        let start_id = match runtime {
            SignInRuntime::ChatGpt => "start-chatgpt-login",
            SignInRuntime::Claude => "start-claude-login",
            SignInRuntime::Antigravity => "start-antigravity-login",
        };
        if self.login.is_none() {
            let allowed = self.terminal.as_ref().is_some_and(|access| access.allowed);
            view = view.child(
                button(
                    start_id,
                    if allowed {
                        "Sign in on the host"
                    } else {
                        "Terminal access required"
                    },
                )
                .primary()
                .disabled(!allowed)
                .on_click(
                    cx.listener(move |app, _, window, cx| app.open_login(runtime, window, cx)),
                ),
            );
        }

        let Some(login) = self.login.as_ref().filter(|login| login.runtime == runtime) else {
            return view;
        };
        let state = match login.phase {
            LoginPhase::Opening | LoginPhase::WaitingForReview => {
                "Waiting for the host to review the command…"
            }
            LoginPhase::Review => "Review the command before it runs.",
            LoginPhase::Starting => "Starting the reviewed command on the host…",
            LoginPhase::Running => match runtime {
                SignInRuntime::Antigravity => "Waiting for Google sign-in on the host to finish.",
                SignInRuntime::ChatGpt | SignInRuntime::Claude => {
                    "Waiting for the browser sign-in to finish."
                }
            },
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
            let (run_id, cancel_id) = match runtime {
                SignInRuntime::ChatGpt => ("run-chatgpt-login", "cancel-chatgpt-login"),
                SignInRuntime::Claude => ("run-claude-login", "cancel-claude-login"),
                SignInRuntime::Antigravity => ("run-antigravity-login", "cancel-antigravity-login"),
            };
            card =
                card.child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            button(run_id, "Run").primary().on_click(
                                cx.listener(|app, _, window, cx| app.run_login(window, cx)),
                            ),
                        )
                        .child(button(cancel_id, "Cancel").on_click(
                            cx.listener(|app, _, window, cx| app.cancel_login(window, cx)),
                        )),
                );
        }
        if login.runtime == SignInRuntime::ChatGpt
            && login.runtime.shows_terminal_output()
            && login.device_code.is_none()
            && !login.screen.is_empty()
        {
            let screen = rendered_screen(&login.screen);
            card = card
                .child(div().text_xs().text_color(muted).child(
                    "At the sign-in page, enter the one-time code printed in this host output.",
                ))
                .child(terminal_output("chatgpt-terminal", screen, &mono, cx));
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
        if login.runtime == SignInRuntime::Claude
            && login.runtime.shows_terminal_output()
            && !login.screen.is_empty()
        {
            let screen = rendered_screen(&login.screen);
            card = card.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("Follow the host output, then paste the code here."),
            );
            card = card.child(terminal_output("claude-terminal", screen, &mono, cx));
        }
        if login.runtime.asks_for_code()
            && login.phase == LoginPhase::Running
            && let Some(input) = &login.code
        {
            let value = input.read(cx).value();
            let ready = login.runtime.auth_code(&value).is_some();
            let (label, send_id) = match login.runtime {
                SignInRuntime::Antigravity => {
                    ("Paste the code Google shows.", "send-antigravity-code")
                }
                SignInRuntime::Claude | SignInRuntime::ChatGpt => {
                    ("Paste the code Claude Code shows.", "send-claude-code")
                }
            };
            card = card
                .child(div().text_sm().child(label))
                .child(keyboard_on_tap(
                    Input::new(input),
                    input.read(cx).focus_handle(cx),
                ))
                .child(
                    button(send_id, "Send code")
                        .primary()
                        .disabled(!ready)
                        .on_click(
                            cx.listener(|app, _, window, cx| app.send_login_code(window, cx)),
                        ),
                );
            if let Some(error) = &login.code_error {
                card = card.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(error.clone()),
                );
            }
        }
        if let Some(url) = &login.sign_in_url {
            let target = url.clone();
            let (id, label) = match runtime {
                SignInRuntime::ChatGpt => ("chatgpt-device-page", "Open ChatGPT sign-in"),
                SignInRuntime::Claude => ("claude-sign-in-page", "Open Claude sign-in"),
                SignInRuntime::Antigravity => ("antigravity-sign-in-page", "Open Google sign-in"),
            };
            card = card.child(
                Link::new(id)
                    .on_click(cx.listener(move |_, _, _, cx| open_stock_page(cx, &target)))
                    .child(label),
            );
        }
        if let Some(summary) = &login.summary {
            card = card.child(div().text_sm().child(summary.clone()));
        }
        if matches!(login.phase, LoginPhase::Finished | LoginPhase::Failed) {
            let (retry_id, close_id) = match runtime {
                SignInRuntime::ChatGpt => ("retry-chatgpt-login", "close-chatgpt-login"),
                SignInRuntime::Claude => ("retry-claude-login", "close-claude-login"),
                SignInRuntime::Antigravity => {
                    ("retry-antigravity-login", "close-antigravity-login")
                }
            };
            card =
                card.child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            button(retry_id, "Sign in again")
                                .primary()
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.cancel_login(window, cx);
                                    app.open_login(runtime, window, cx);
                                })),
                        )
                        .child(button(close_id, "Close").on_click(
                            cx.listener(|app, _, window, cx| app.cancel_login(window, cx)),
                        )),
                );
        }
        view.child(card)
    }
}

fn rendered_screen(screen: &str) -> String {
    screen
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}

fn terminal_output(
    id: &'static str,
    screen: String,
    mono: &SharedString,
    cx: &mut Context<Mobile>,
) -> impl IntoElement {
    div()
        .id(id)
        .p_2()
        .rounded_md()
        .bg(cx.theme().background)
        .max_h(px(320.))
        .overflow_y_scroll()
        .font_family(mono.clone())
        .text_xs()
        .child(screen)
}
