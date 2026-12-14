use crate::appearance::Step;
use crate::platform::cli_path;
use crate::{appearance::Palette, kit, platform::versions, version::VERSION};
use gpui::{prelude::*, *};

pub(super) struct About {
    companion: Result<String, String>,
    checking: bool,
    _updates: Subscription,
    notice: Option<String>,
    launcher: Option<(cli_path::Launcher, cli_path::Status)>,
    launcher_error: Option<String>,
}
impl About {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async { versions::companion() })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.companion = result;
                cx.notify();
            });
        })
        .detach();
        Self {
            companion: Ok(String::new()),
            checking: false,
            _updates: cx.observe_global::<crate::updates::Updates>(|_, cx| cx.notify()),
            notice: None,
            launcher: crate::platform::cli_launcher().map(|launcher| {
                let status = launcher.status();
                (launcher, status)
            }),
            launcher_error: None,
        }
    }

    fn install_launcher(&mut self, cx: &mut Context<Self>) {
        let Some((launcher, status)) = &mut self.launcher else {
            return;
        };
        self.launcher_error = launcher
            .install()
            .err()
            .map(|e| format!("Could not write {}: {e}", launcher.path().display()));
        *status = launcher.status();
        cx.notify();
    }

    /// The `ox` command for a terminal, offered by a copy installed from the DMG.
    fn command_line(&self, p: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let (launcher, status) = self.launcher.as_ref()?;
        let path = launcher.path().display();
        let (text, action) = match status {
            cli_path::Status::Missing => (
                "The ox command is inside OX Desktop. Install it for your terminal to run commands such as ox host project add.".to_owned(),
                Some("Install ox in PATH"),
            ),
            cli_path::Status::Stale => (
                format!("{path} starts a copy of OX Desktop at another location."),
                Some("Use this OX Desktop for ox"),
            ),
            cli_path::Status::Installed => (
                format!("The ox command is installed at {path}. If a new terminal cannot find ox, add its folder to PATH:"),
                None,
            ),
            cli_path::Status::Other => (
                format!("The ox command at {path} belongs to another installation."),
                None,
            ),
        };
        let command = cli_path::path_command(std::env::var_os("SHELL").as_deref());
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .pt_2()
                .child(div().text_size(p.text(Step::Ui)).child(text))
                .children(action.map(|label| {
                    div().child(kit::button(
                        p,
                        "ox-cli-path-install",
                        label,
                        false,
                        true,
                        cx.listener(|s, _, _, cx| s.install_launcher(cx)),
                    ))
                }))
                .when(*status == cli_path::Status::Installed, |section| {
                    section.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(p.text(Step::Meta))
                                    .text_color(rgb(p.muted))
                                    .child(command),
                            )
                            .child(kit::copy_message(
                                p,
                                "ox-cli-path-copy",
                                "ox-cli-path".to_owned(),
                                command,
                            )),
                    )
                })
                .children(self.launcher_error.clone().map(|e| {
                    div()
                        .text_size(p.text(Step::Ui))
                        .text_color(rgb(p.warning))
                        .child(e)
                })),
        )
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        if crate::updates::supported(cx) {
            crate::updates::perform_action(cx);
            return;
        }
        if self.checking {
            return;
        }
        self.checking = true;
        self.notice = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async { versions::check() }).await;
            let _ = this.update(cx, |s, cx| {
                s.checking = false;
                s.notice = Some(match result {
                    Ok(update) => match update.available {
                        Some(version) => format!("OX {version} is available. Run the installer with --desktop to update the app, host and CLI and enable background updates."),
                        None => format!("OX {} is up to date.", update.installed),
                    },
                    Err(message) => message,
                });
                cx.notify();
            });
        }).detach();
    }
}
impl Render for About {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::app::guard(cx, |cx| self.draw(cx).into_any_element())
    }
}

impl About {
    fn draw(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::get(cx);
        let (label, mismatch) = match &self.companion {
            Ok(v) if v.is_empty() => (format!("OX Desktop {VERSION} · Checking companion…"), false),
            Ok(v) if v == VERSION => (format!("OX Desktop and ox CLI {VERSION}"), false),
            Ok(v) => (
                format!(
                    "Version mismatch. OX Desktop {VERSION} · ox CLI {v}. Reinstall with --desktop to match them."
                ),
                true,
            ),
            Err(e) => (format!("OX Desktop {VERSION} · {e}"), true),
        };
        let (action, enabled) = if crate::updates::supported(cx) {
            crate::updates::action_label(cx)
        } else if self.checking {
            ("Checking…", false)
        } else {
            ("Check for updates", true)
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(rgb(p.line))
            .bg(rgb(p.panel))
            .child(
                div()
                    .text_size(p.text(Step::Ui))
                    .text_color(rgb(if mismatch { p.warning } else { p.fg }))
                    .child(label),
            )
            .child(div().child(kit::button(
                p,
                "ox-update-check",
                action,
                false,
                enabled
                    && (matches!(&self.companion, Ok(v) if v == VERSION)
                        || (crate::updates::supported(cx) && crate::updates::can_act(cx))),
                cx.listener(|s, _, _, cx| s.check(cx)),
            )))
            .when(crate::updates::can_schedule(cx), |section| {
                section.child(kit::button(
                    p,
                    "ox-about-update-when-idle",
                    "Restart when idle",
                    false,
                    true,
                    |_, _, cx| crate::updates::schedule_idle(cx),
                ))
            })
            .children(if crate::updates::supported(cx) {
                let text = crate::updates::about(cx);
                (!text.is_empty()).then(|| {
                    div()
                        .text_size(p.text(Step::Ui))
                        .child(text)
                        .into_any_element()
                })
            } else {
                self.notice.clone().filter(|s| !s.is_empty()).map(|text| {
                    kit::banner_tone_dismiss(
                        p,
                        "about-update-notice",
                        "about-update-notice-dismiss",
                        p.accent,
                        text,
                        cx.listener(|s, _, _, cx| {
                            s.notice = None;
                            cx.notify();
                        }),
                    )
                    .into_any_element()
                })
            })
            .children(self.command_line(p, cx))
            .child(
                div()
                    .pt_2()
                    .text_size(p.text(Step::Meta))
                    .text_color(rgb(p.muted))
                    .child("Made by Oscar"),
            )
            .child(
                div()
                    .text_size(p.text(Step::Meta))
                    .text_color(rgb(p.muted))
                    .child("Weather data from MET Norway (CC BY 4.0)"),
            )
    }
}
