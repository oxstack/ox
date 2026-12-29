use super::{Mobile, Screen, button, scroll};
use crate::{
    arcade::{self, Palette, Tone},
    keyboard_on_tap, reconnect, remote,
    signin_policy::{Outcome, Reattach, SignInResult, SignInRuntime},
    turn_review,
};
use gpui::{
    AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window,
    div, px, rgb,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _,
    input::{Input, InputEvent, InputState},
};
use ox_host_web::{
    client::{Operator, PairedClient},
    terminal_protocol::{Event, OpenTerminal, codex_device_code},
};
use std::{
    cell::Cell,
    io,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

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
///
/// The provider's page opens in another app, and the phone may suspend OX
/// there. The host keeps the process for a while, so a lost connection leaves
/// this value as it is and attaches to the same process again.
pub(super) struct SubscriptionLogin {
    runtime: SignInRuntime,
    phase: LoginPhase,
    client: PairedClient,
    /// The host's ID for this sign-in. An older host sends none and ends the
    /// process with the connection.
    kept: Option<String>,
    /// When to try a lost connection to a kept sign-in again.
    reattach: Reattach,
    /// Set when the person leaves before the opening connection is ready.
    abandoned: Rc<Cell<bool>>,
    result: Option<SignInResult>,
    exit: Option<i32>,
    operator: Option<Arc<Operator>>,
    review: Option<(String, PathBuf)>,
    screen: String,
    sign_in_url: Option<String>,
    device_code: Option<String>,
    code: Option<Entity<InputState>>,
    code_error: Option<String>,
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
    Reconnecting,
    /// The command succeeded and the host is reading the account it saved.
    Checking,
    Ended,
}

impl SubscriptionLogin {
    fn opening(
        runtime: SignInRuntime,
        client: PairedClient,
        window: &mut Window,
        cx: &mut Context<Mobile>,
    ) -> Self {
        let mut login = Self {
            runtime,
            phase: LoginPhase::Opening,
            client,
            kept: None,
            reattach: Reattach::default(),
            abandoned: Rc::default(),
            result: None,
            exit: None,
            operator: None,
            review: None,
            screen: String::new(),
            sign_in_url: None,
            device_code: None,
            code: None,
            code_error: None,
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
            login._code_events =
                Some(cx.subscribe_in(&code, window, |app, _, event, window, cx| {
                    super::keyboard(event, window, cx);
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

    fn fail(&mut self, title: String, window: &mut Window, cx: &mut Context<Mobile>) {
        self.end(
            SignInResult {
                outcome: Outcome::Failed,
                title,
                detail: None,
            },
            window,
            cx,
        );
    }

    fn end(&mut self, result: SignInResult, window: &mut Window, cx: &mut Context<Mobile>) {
        self.forget_output(window, cx);
        self.phase = LoginPhase::Ended;
        self.kept = None;
        self.result = Some(result);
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
            let _ = this.update_in(cx, |app, window, cx| {
                app.status = None;
                app.account.loaded = true;
                match result {
                    Ok(status) => {
                        app.settings_ui.facts.update(status.facts);
                        app.account.value = status.account;
                        app.account.claude = status.claude;
                        app.web_search_enabled = status.web_search_enabled;
                        app.account.error = status.account_error;
                        app.terminal = Some(TerminalAccess {
                            allowed: status.terminal,
                            device: status.device,
                        });
                    }
                    Err(error) => app.account.error = Some(error.to_string()),
                }
                app.login_account_read(window, cx);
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
            let _ = this.update_in(cx, |app, window, cx| {
                app.status = None;
                app.account.loaded = true;
                match result {
                    Ok(accounts) => {
                        app.account.value = accounts.chatgpt;
                        app.account.claude = accounts.claude;
                        app.web_search_enabled = accounts.web_search_enabled;
                        app.account.error = None;
                    }
                    Err(error) => app.account.error = Some(error.to_string()),
                }
                app.login_account_read(window, cx);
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
        let mut login = SubscriptionLogin::opening(runtime, client.clone(), window, cx);
        let abandoned = login.abandoned.clone();
        let task = cx.background_spawn(async move { remote::login(client, request) });
        login._opening = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            if abandoned.get() {
                if let Ok(operator) = result {
                    cx.background_spawn(async move { remote::abandon_login(&operator) })
                        .await;
                }
                return;
            }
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
                    login.fail(error.to_string(), window, cx);
                }
                cx.notify();
                return;
            }
        };
        let Some(login) = self.login.as_mut() else {
            return;
        };
        if login.phase == LoginPhase::Opening {
            login.phase = LoginPhase::WaitingForReview;
        }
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
        let Some(login) = self.login.as_mut() else {
            return;
        };
        let mut ended = false;
        match event {
            Event::Review { review, cwd, .. } => {
                login.review = Some((review, cwd));
                login.phase = LoginPhase::Review;
            }
            Event::Running { running: true } => {
                if matches!(
                    login.phase,
                    LoginPhase::WaitingForReview
                        | LoginPhase::Review
                        | LoginPhase::Starting
                        | LoginPhase::Reconnecting
                ) {
                    login.phase = LoginPhase::Running;
                    login.reattach.shown(Instant::now());
                }
            }
            Event::Login { login: id } => login.kept = Some(id),
            Event::Viewport(viewport) => {
                // The host's output stays in this view only. The app opens
                // just the official page these parsers accept, never a URL
                // it guesses at. Antigravity has no screen fallback and its
                // raw screen is dropped because it may echo a pasted code.
                let screen = viewport.grid.contents();
                login.capture_url(viewport.login_url.as_deref(), &screen);
                if login.runtime == SignInRuntime::ChatGpt
                    && login.sign_in_url.is_some()
                    && let Some(code) = codex_device_code(&screen)
                {
                    login.device_code = Some(code.to_owned());
                }
                if login.runtime.shows_terminal_output() {
                    login.screen = screen;
                }
            }
            Event::Error { error } => {
                // The host restarted or let the sign-in go while the phone was
                // away. Its reason speaks of a terminal nobody opened here.
                let error = if login.phase == LoginPhase::Reconnecting {
                    "The host no longer has this sign-in. Start it again.".to_owned()
                } else {
                    error
                };
                login.fail(error, window, cx);
                ended = true;
            }
            Event::Exit { exit } => {
                login.forget_output(window, cx);
                login.kept = None;
                login.exit = exit;
                login.phase = LoginPhase::Checking;
                ended = true;
            }
            Event::Running { running: false }
            | Event::Session { .. }
            | Event::Sessions { .. }
            | Event::Closed { .. }
            | Event::Notice { .. }
            | Event::Unknown(_) => {}
        }
        if ended {
            self.refresh_accounts(window, cx);
        }
        cx.notify();
    }

    /// The account the host reports once the command has ended decides what
    /// the sign-in achieved.
    fn login_account_read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.home_host_name();
        let account = &self.account;
        let Some(login) = self
            .login
            .as_mut()
            .filter(|login| login.phase == LoginPhase::Checking)
        else {
            return;
        };
        let signed_in = match login.runtime {
            _ if account.error.is_some() => None,
            SignInRuntime::ChatGpt => Some(account.value.is_some()),
            SignInRuntime::Claude => Some(account.claude),
            SignInRuntime::Antigravity => None,
        };
        let result = login.runtime.result(login.exit, signed_in, &host);
        login.end(result, window, cx);
    }

    /// The connection ended before the command did. A host that keeps the
    /// sign-in still has the process, its page and its code prompt.
    fn login_disconnected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(login) = self.login.as_mut() else {
            return;
        };
        if matches!(login.phase, LoginPhase::Checking | LoginPhase::Ended) {
            return;
        }
        login.operator = None;
        if login.kept.is_some() {
            login.phase = LoginPhase::Reconnecting;
            login.reattach.lost(Instant::now());
            self.attach_login(window, cx);
        } else {
            login.fail(
                "The sign-in stopped when OX lost its connection to the host. This can happen while the browser is open. Updating the host lets it wait for you."
                    .to_owned(),
                window,
                cx,
            );
            self.refresh_accounts(window, cx);
        }
        cx.notify();
    }

    /// Try a lost sign-in again at once, now that the app is in front.
    pub(super) fn reconnect_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(login) = self
            .login
            .as_mut()
            .filter(|login| login.phase == LoginPhase::Reconnecting)
        else {
            return;
        };
        let now = Instant::now();
        login.reattach.activated(now);
        // An attempt in flight has no wait. It goes on, or fails and is retried.
        if login.reattach.wait(now).is_some() {
            self.attach_login(window, cx);
        }
    }

    /// Attach to the kept sign-in again, for as long as OX is in front.
    /// [`Self::reconnect_login`] resumes when it returns there.
    fn attach_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(login) = self
            .login
            .as_mut()
            .filter(|login| login.phase == LoginPhase::Reconnecting && login.operator.is_none())
        else {
            return;
        };
        let Some(session) = login.kept.clone() else {
            return;
        };
        let client = login.client.clone();
        login._opening = Some(cx.spawn_in(window, async move |this, cx| {
            // The count stays with the sign-in: a connection that opens and
            // drops again continues it instead of starting over.
            while let Ok(Some(wait)) =
                this.update_in(cx, |app, window, cx| app.next_attach(window, cx))
            {
                cx.background_executor().timer(wait).await;
                if !this
                    .update_in(cx, |app, window, _| app.start_attach(window))
                    .unwrap_or(false)
                {
                    return;
                }
                let (client, session) = (client.clone(), session.clone());
                let attached = cx
                    .background_spawn(async move {
                        remote::login(client, OpenTerminal::Attach { session })
                    })
                    .await;
                let error = match attached {
                    Ok(operator) => {
                        let _ = this.update_in(cx, |app, window, cx| {
                            app.login_opened(Ok(operator), window, cx)
                        });
                        return;
                    }
                    Err(error) => error,
                };
                let _ = this.update_in(cx, |app, window, cx| app.attach_failed(error, window, cx));
            }
        }));
    }

    /// How long until the next attempt to return to the sign-in, or `None`
    /// once there is none: it is over, or OX is behind another app.
    fn next_attach(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Duration> {
        let now = Instant::now();
        let login = self
            .login
            .as_mut()
            .filter(|login| login.phase == LoginPhase::Reconnecting)?;
        if !window.is_window_active() {
            return None;
        }
        if login.reattach.expired(now) {
            login.fail(
                "The host could not be reached in time, so it ended the sign-in.".to_owned(),
                window,
                cx,
            );
            cx.notify();
            return None;
        }
        login.reattach.wait(now)
    }

    fn start_attach(&mut self, window: &Window) -> bool {
        let Some(login) = self
            .login
            .as_mut()
            .filter(|login| login.phase == LoginPhase::Reconnecting && window.is_window_active())
        else {
            return false;
        };
        login.reattach.opening();
        true
    }

    /// Only an answer that another attempt cannot change ends the sign-in.
    fn attach_failed(&mut self, error: io::Error, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        let host = self.home_host_name();
        let Some(login) = self.login.as_mut() else {
            return;
        };
        login.reattach.failed(error.kind(), now);
        if login.reattach.refused() {
            login.fail(reconnect::refused_text(&host), window, cx);
        } else if login.reattach.wait(now).is_none() {
            login.fail(error.to_string(), window, cx);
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
            Err(error) => login.fail(error.to_string(), window, cx),
        }
        cx.notify();
    }

    pub(super) fn cancel_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut login) = self.login.take() {
            let operator = login.operator.take();
            login.forget_output(window, cx);
            // The host would keep the process for this phone. Nobody returns
            // to a sign-in that was left, so end it now; the host does the same
            // later if this does not arrive.
            if let Some(kept) = login.kept.take() {
                let client = login.client.clone();
                cx.background_spawn(async move {
                    let _ = remote::end_login(client, kept);
                })
                .detach();
            } else if let Some(operator) = operator {
                // The host has not named the sign-in yet, and may be starting it.
                cx.background_spawn(async move { remote::abandon_login(&operator) })
                    .detach();
            } else if login.phase == LoginPhase::Opening
                && let Some(opening) = login._opening.take()
            {
                login.abandoned.set(true);
                opening.detach();
            }
        }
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

    /// Structured account facts for the Settings rows. `checking` means the
    /// host has not answered yet; errors are carried separately from sign-in.
    pub(super) fn chatgpt_account(&self) -> crate::settings_ui::AccountState {
        crate::settings_ui::AccountState {
            signed_in: self.account.loaded && self.account.value.is_some(),
            checking: !self.account.loaded,
            error: self.account.error.clone(),
            ..Default::default()
        }
    }

    pub(super) fn claude_account(&self) -> crate::settings_ui::AccountState {
        crate::settings_ui::AccountState {
            signed_in: self.account.loaded && self.account.claude,
            checking: !self.account.loaded,
            error: self.account.error.clone(),
            ..Default::default()
        }
    }

    /// Antigravity uses the host's Google account; this phone cannot claim it
    /// is connected on its own, so the row says `HOST ACCOUNT`.
    pub(super) fn antigravity_account(&self) -> crate::settings_ui::AccountState {
        crate::settings_ui::AccountState {
            host_managed: true,
            error: self.account.error.clone(),
            ..Default::default()
        }
    }

    pub(super) fn account_error(&self) -> Option<&str> {
        self.account.error.as_deref()
    }

    pub(super) fn clear_account_error(&mut self) {
        self.account.error = None;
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
        let palette = Palette::get(cx);
        let mono = cx.theme().mono_font_family.clone();
        let (view_id, status, intro, cartridge) = match runtime {
            SignInRuntime::ChatGpt => (
                "chatgpt-sign-in",
                self.chatgpt_status(),
                "Review the command to start Codex sign-in on the host.",
                ox_desk_core::cartridge::Cartridge::Codex,
            ),
            SignInRuntime::Claude => (
                "claude-sign-in",
                self.claude_status(),
                "Review the command to start Claude Code sign-in on the host.",
                ox_desk_core::cartridge::Cartridge::Claude,
            ),
            SignInRuntime::Antigravity => (
                "antigravity-sign-in",
                self.antigravity_status(),
                "Review the command to start Antigravity sign-in on the host.",
                ox_desk_core::cartridge::Cartridge::Antigravity,
            ),
        };
        let mut overview = arcade::card(palette)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .child(arcade::cartridge(palette, cartridge, true))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(palette.fg))
                            .child(status),
                    ),
            )
            .child(div().text_sm().text_color(rgb(palette.muted)).child(intro));
        if runtime == SignInRuntime::ChatGpt {
            overview = overview.child(div().text_xs().text_color(rgb(palette.muted)).child(
                "Device sign-in must be enabled in the ChatGPT account's security settings.",
            ));
        }
        if runtime == SignInRuntime::Antigravity {
            overview = overview.child(div().text_xs().text_color(rgb(palette.muted)).child(
                "The host prints Google's sign-in page and accepts the code Google gives you. This phone opens only the complete page the host captured.",
            ));
        }
        let mut view = scroll(view_id).child(overview);

        match &self.terminal {
            None => {
                view = view
                    .child(arcade::banner(
                        palette,
                        Tone::Accent,
                        "CHECKING",
                        "Checking terminal access…",
                        cx,
                    ))
                    .child(
                        button("check-terminal", "Check again").on_click(cx.listener(
                            |app, _, window, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                app.refresh_sign_in_status(window, cx);
                            },
                        )),
                    );
            }
            Some(access) if !access.allowed => {
                let grant = self.grant_command();
                let copy = grant.clone();
                view = view.child(
                    arcade::card(palette)
                        .border_color(rgb(palette.warning))
                        .child(arcade::eyebrow(
                            palette,
                            Tone::Warning,
                            "TERMINAL ACCESS OFF",
                            cx,
                        ))
                        .child(div().text_sm().text_color(rgb(palette.fg)).child(
                            "Terminal access is off for this device. In OX Desktop, open Settings → Remote access and allow terminal access. On a headless host, run:",
                        ))
                        .child(
                            arcade::mono_well(palette, cx)
                                .child("ox host devices")
                                .child(grant),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    button("copy-terminal-grant", "Copy command").on_click(
                                        cx.listener(move |app, _, _, cx| {
                                            copy_sign_in_text(
                                                app,
                                                &copy,
                                                "Copied command.",
                                                "Could not copy command.",
                                                cx,
                                            );
                                        }),
                                    ),
                                )
                                .child(
                                    button("recheck-terminal", "Check again").on_click(
                                        cx.listener(|app, _, window, cx| {
                                            arcade::haptics::trigger(
                                                arcade::haptics::Haptic::Light,
                                            );
                                            app.refresh_sign_in_status(window, cx);
                                        }),
                                    ),
                                ),
                        ),
                );
            }
            Some(_) => {
                view = view.child(arcade::banner(
                    palette,
                    Tone::Success,
                    "TERMINAL READY",
                    "Terminal access is allowed for this device.",
                    cx,
                ));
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
                arcade::primary_keycap(
                    button(
                        start_id,
                        if allowed {
                            "Sign in on the host"
                        } else {
                            "Terminal access required"
                        },
                    ),
                    palette,
                )
                .w_full()
                .disabled(!allowed)
                .on_click(cx.listener(move |app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Medium);
                    app.open_login(runtime, window, cx);
                })),
            );
        }

        let Some(login) = self.login.as_ref().filter(|login| login.runtime == runtime) else {
            return view;
        };
        let (phase_tone, phase_pill, state) = match login.phase {
            LoginPhase::Opening | LoginPhase::WaitingForReview => (
                Tone::Accent,
                "PREPARING",
                "Waiting for the host to review the command…",
            ),
            LoginPhase::Review => (
                Tone::Warning,
                "REVIEW",
                "Review the command before it runs.",
            ),
            LoginPhase::Starting => (
                Tone::Accent,
                "STARTING",
                "Starting the reviewed command on the host…",
            ),
            LoginPhase::Running => (
                Tone::Success,
                "RUNNING",
                match runtime {
                    SignInRuntime::Antigravity => {
                        "Waiting for Google sign-in on the host to finish."
                    }
                    SignInRuntime::ChatGpt | SignInRuntime::Claude => {
                        "Waiting for the browser sign-in to finish."
                    }
                },
            ),
            LoginPhase::Reconnecting => (
                Tone::Warning,
                "RECONNECTING",
                "The sign-in is still open on the host. Reconnecting…",
            ),
            LoginPhase::Checking => (
                Tone::Accent,
                "CHECKING",
                "Checking the account on the host…",
            ),
            LoginPhase::Ended => match &login.result {
                Some(result) => (
                    match result.outcome {
                        Outcome::SignedIn => Tone::Success,
                        Outcome::Unconfirmed => Tone::Accent,
                        Outcome::Failed => Tone::Error,
                    },
                    match result.outcome {
                        Outcome::SignedIn => "SIGNED IN",
                        Outcome::Unconfirmed => "FINISHED",
                        Outcome::Failed => "NOT SIGNED IN",
                    },
                    result.title.as_str(),
                ),
                None => (Tone::Error, "ENDED", "The sign-in has ended."),
            },
        };
        let mut card = arcade::card(palette)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(arcade::eyebrow(palette, phase_tone, "HOST SIGN-IN", cx))
                    .child(arcade::status_pill(palette, phase_tone, phase_pill, cx)),
            )
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(palette.fg))
                    .child(state.to_owned()),
            );
        if let Some((command, cwd)) = &login.review {
            card = card.child(
                arcade::mono_well(palette, cx)
                    .child(arcade::eyebrow(palette, Tone::Muted, "COMMAND", cx))
                    .child(command.clone())
                    .child(arcade::eyebrow(palette, Tone::Muted, "FOLDER", cx))
                    .child(cwd.display().to_string()),
            );
        }
        if login.phase == LoginPhase::Review {
            let (run_id, cancel_id) = match runtime {
                SignInRuntime::ChatGpt => ("run-chatgpt-login", "cancel-chatgpt-login"),
                SignInRuntime::Claude => ("run-claude-login", "cancel-claude-login"),
                SignInRuntime::Antigravity => ("run-antigravity-login", "cancel-antigravity-login"),
            };
            card = card.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        arcade::primary_keycap(button(run_id, "Run"), palette)
                            .flex_1()
                            .on_click(cx.listener(|app, _, window, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Medium);
                                app.run_login(window, cx);
                            })),
                    )
                    .child(button(cancel_id, "Cancel").on_click(cx.listener(
                        |app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.cancel_login(window, cx);
                        },
                    ))),
            );
        }
        if login.runtime == SignInRuntime::ChatGpt
            && login.runtime.shows_terminal_output()
            && login.device_code.is_none()
            && !login.screen.is_empty()
        {
            let screen = rendered_screen(&login.screen);
            card = card
                .child(div().text_xs().text_color(rgb(palette.muted)).child(
                    "At the sign-in page, enter the one-time code printed in this host output.",
                ))
                .child(terminal_output("chatgpt-terminal", screen, palette, cx));
        }
        if let Some(code) = &login.device_code {
            let copy = code.clone();
            card =
                card.child(arcade::eyebrow(palette, Tone::Accent, "ONE-TIME CODE", cx))
                    .child(
                        arcade::mono_well(palette, cx).child(
                            div()
                                .font_family(mono.clone())
                                .text_xl()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgb(palette.accent))
                                .child(code.clone()),
                        ),
                    )
                    .child(button("copy-chatgpt-code", "Copy code").w_full().on_click(
                        cx.listener(move |app, _, _, cx| {
                            copy_sign_in_text(
                                app,
                                &copy,
                                "Copied one-time code.",
                                "Could not copy one-time code.",
                                cx,
                            );
                        }),
                    ));
        }
        if login.runtime == SignInRuntime::Claude
            && login.runtime.shows_terminal_output()
            && !login.screen.is_empty()
        {
            let screen = rendered_screen(&login.screen);
            card = card
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child("Follow the host output, then paste the code here."),
                )
                .child(terminal_output("claude-terminal", screen, palette, cx));
        }
        let asks_for_code = login.runtime.asks_for_code()
            && matches!(login.phase, LoginPhase::Running | LoginPhase::Reconnecting)
            && login.code.is_some();
        if let Some(url) = &login.sign_in_url {
            let target = url.clone();
            let (id, label) = match runtime {
                SignInRuntime::ChatGpt => ("chatgpt-device-page", "Open ChatGPT sign-in"),
                SignInRuntime::Claude => ("claude-sign-in-page", "Open Claude sign-in"),
                SignInRuntime::Antigravity => ("antigravity-sign-in-page", "Open Google sign-in"),
            };
            let open_btn = if asks_for_code {
                button(id, label).w_full()
            } else {
                arcade::primary_keycap(button(id, label), palette).w_full()
            };
            card = card.child(open_btn.on_click(cx.listener(move |_, _, _, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                cx.open_url(&target);
            })));
            // For signing in with a browser on another device.
            let link = url.clone();
            card = card.child(button("copy-sign-in-link", "Copy link").w_full().on_click(
                cx.listener(move |app, _, _, cx| {
                    copy_sign_in_text(
                        app,
                        &link,
                        "Copied sign-in link.",
                        "Could not copy the sign-in link.",
                        cx,
                    );
                }),
            ));
        }
        if asks_for_code && let Some(input) = &login.code {
            let value = input.read(cx).value();
            let ready =
                login.phase == LoginPhase::Running && login.runtime.auth_code(&value).is_some();
            let (label, send_id) = match login.runtime {
                SignInRuntime::Antigravity => {
                    ("Paste the code Google shows.", "send-antigravity-code")
                }
                SignInRuntime::Claude | SignInRuntime::ChatGpt => {
                    ("Paste the code Claude Code shows.", "send-claude-code")
                }
            };
            card = card
                .child(div().text_sm().text_color(rgb(palette.fg)).child(label))
                .child(keyboard_on_tap(
                    Input::new(input).min_h(px(arcade::TOUCH_TARGET)),
                    input.read(cx).focus_handle(cx),
                ))
                .child(
                    arcade::primary_keycap(button(send_id, "Send code"), palette)
                        .w_full()
                        .disabled(!ready)
                        .on_click(cx.listener(|app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                            app.send_login_code(window, cx);
                        })),
                );
            if let Some(error) = &login.code_error {
                card = card.child(arcade::banner_dismiss(
                    palette,
                    Tone::Error,
                    "CODE ERROR",
                    error.clone(),
                    "dismiss-login-code-error",
                    cx.listener(|app, _, _, cx| {
                        if let Some(login) = app.login.as_mut() {
                            login.code_error = None;
                        }
                        cx.notify();
                    }),
                    cx,
                ));
            }
        }
        if let Some(detail) = login
            .result
            .as_ref()
            .and_then(|result| result.detail.clone())
        {
            card = card.child(div().text_sm().text_color(rgb(palette.muted)).child(detail));
        }
        if let Some(result) = &login.result {
            let (retry_id, close_id) = match runtime {
                SignInRuntime::ChatGpt => ("retry-chatgpt-login", "close-chatgpt-login"),
                SignInRuntime::Claude => ("retry-claude-login", "close-claude-login"),
                SignInRuntime::Antigravity => {
                    ("retry-antigravity-login", "close-antigravity-login")
                }
            };
            let failed = result.outcome == Outcome::Failed;
            let retry = button(retry_id, if failed { "Try again" } else { "Sign in again" })
                .on_click(cx.listener(move |app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Medium);
                    app.cancel_login(window, cx);
                    app.open_login(runtime, window, cx);
                }));
            let close = button(close_id, if failed { "Close" } else { "Done" }).on_click(
                cx.listener(move |app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    if failed {
                        app.cancel_login(window, cx);
                    } else {
                        app.navigate(Screen::Settings, window, cx);
                    }
                }),
            );
            let (primary, secondary) = if failed {
                (retry, close)
            } else {
                (close, retry)
            };
            card = card.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(arcade::primary_keycap(primary, palette).flex_1())
                    .child(secondary),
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
    palette: Palette,
    cx: &mut Context<Mobile>,
) -> impl IntoElement {
    arcade::mono_well(palette, cx)
        .id(id)
        .max_h(px(320.))
        .overflow_y_scroll()
        .text_xs()
        .child(screen)
}

fn copy_sign_in_text(
    app: &mut Mobile,
    text: &str,
    copied_notice: &'static str,
    failed_notice: &'static str,
    cx: &mut Context<Mobile>,
) {
    let ok = turn_review::write_clipboard(text);
    if ok {
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        app.notice = Some(copied_notice.into());
    } else {
        arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
        app.notice = Some(failed_notice.into());
    }
    cx.notify();
}
