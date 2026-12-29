//! Updates and versions: how the host installs OX, this desktop's own version and
//! check, and the ox command.
use super::hosts::{update_command, update_controls};
use super::rail::SearchField;
use super::{Page, Preferences};
use crate::appearance::Step;
use crate::platform::cli_path;
use crate::{appearance::Palette, kit, platform::versions, version::VERSION};
use gpui::{prelude::*, *};
use ox_desk_core::desktop_behavior::Behavior;
use ox_host_web::host_updates::{Command, Mode};

pub(super) struct About {
    companion: Result<String, String>,
    checking: bool,
    _updates: Subscription,
    notice: Option<String>,
    launcher: Option<(cli_path::Launcher, cli_path::Status)>,
    launcher_error: Option<String>,
}
/// The mode in force on a desktop install: with background checks off in OX
/// Desktop, nothing runs unasked, whatever the host has stored.
fn mode_in_force(stored: Mode, background: bool) -> Mode {
    if background { stored } else { Mode::Manual }
}

/// Whether choosing `mode` must turn the background checks on again.
fn needs_background_checks(mode: Mode, background: bool) -> bool {
    mode != Mode::Manual && !background
}

impl Preferences {
    /// Read how the host updates, or change it.
    pub(super) fn host_updates(&mut self, command: Command, cx: &mut Context<Self>) {
        if self.updates_busy {
            return;
        }
        let changes = !matches!(command, Command::Status);
        if changes {
            self.updates_busy = true;
            self.saved = false;
            self.notices.clear(Page::About);
        }
        cx.notify();
        let host = self.link.remote().cloned();
        let task = cx.background_spawn(async move {
            update_command(host.as_ref(), command).map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if changes {
                    s.updates_busy = false;
                }
                match result {
                    Ok(status) => {
                        s.update_status = Some(Ok(status));
                        if changes {
                            s.saved = true;
                        }
                        if let Command::SetMode { mode } = command {
                            s.allow_background_updates(mode, cx);
                        }
                    }
                    Err(e) if changes => s.report(Page::About, Err(e), "", cx),
                    Err(e) => s.update_status = Some(Err(e)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Automatic and Download need the background checks an older release could turn
    /// off here. Manual leaves them on: the host's mode alone stops them, and the
    /// phone or `ox host update automatic` can change only that mode back.
    fn allow_background_updates(&mut self, mode: Mode, cx: &mut Context<Self>) {
        let current = match (&self.remote_behavior, self.link.remote()) {
            (_, None) => cx.global::<super::behavior::Active>().0,
            (Some(Ok(behavior)), Some(_)) => *behavior,
            _ => return,
        };
        if !needs_background_checks(mode, current.background_updates) {
            return;
        }
        let next = Behavior {
            background_updates: true,
            ..current
        };
        self.save_behavior_on(self.link.remote().cloned(), current, next, cx);
    }

    pub(super) fn about_page(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let remote = self.link.remote();
        let behavior = self.host_behavior(p, cx);
        let background = behavior.as_ref().map_or(true, |b| b.background_updates);
        let finder = remote.is_none() && crate::updates::finder_install(cx);
        let updates = match (&self.update_status, behavior) {
            // A copy from the DMG has no package store: OX Desktop installs
            // its updates itself.
            (_, Ok(b)) if finder => self.preference_choices_on(
                None,
                "Install updates",
                &[
                    (
                        "Install when idle",
                        Behavior {
                            background_updates: true,
                            ..b
                        },
                    ),
                    (
                        "Check manually",
                        Behavior {
                            background_updates: false,
                            ..b
                        },
                    ),
                ],
                b,
                p,
                cx,
            ),
            (Some(Ok(status)), _) if status.managed => kit::col()
                .gap_2()
                .child(kit::small(
                    p,
                    format!("OX {} · {}", status.installed, status.message),
                ))
                .child(update_controls(
                    p,
                    status,
                    if remote.is_none() {
                        mode_in_force(status.mode, background)
                    } else {
                        status.mode
                    },
                    !self.updates_busy && !self.saving,
                    Self::host_updates,
                    cx,
                ))
                .when(remote.is_some() && !background, |view| {
                    view.child(kit::small(
                        p,
                        "OX Desktop on that computer does not check in the background. Choose how to install updates to turn that on again.",
                    ))
                }),
            (Some(Ok(status)), _) => kit::small(
                p,
                format!("OX {} · {}", status.installed, status.message),
            ),
            (Some(Err(e)), _) => kit::col()
                .gap_2()
                .items_start()
                .child(kit::small(p, format!("Could not read how this host updates: {e}")))
                .child(kit::button(
                    p,
                    "retry-host-updates",
                    "Retry",
                    false,
                    true,
                    cx.listener(|s, _, _, cx| s.host_updates(Command::Status, cx)),
                )),
            (None, _) => kit::small(p, "Reading how this host updates…"),
        };
        let heading = remote.map_or_else(
            || "OX updates".to_owned(),
            |host| format!("OX updates · {}", host.name),
        );
        kit::col()
            .gap_4()
            .child(
                self.target(
                    p,
                    SearchField::Updates,
                    kit::col()
                        .gap_3()
                        .child(super::layout::section(p, heading))
                        .child(updates),
                ),
            )
            .child(super::layout::section(p, "This desktop"))
            .child(self.target(p, SearchField::CommandLine, div().child(self.about.clone())))
    }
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
            .child(kit::row().child(kit::button(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn checks_turned_off_in_an_older_release_read_as_manual() {
        for stored in [Mode::Automatic, Mode::Download, Mode::Manual] {
            assert_eq!(mode_in_force(stored, true), stored);
            assert_eq!(mode_in_force(stored, false), Mode::Manual);
        }
    }

    #[::core::prelude::v1::test]
    fn manual_here_leaves_automatic_from_another_client_working() {
        // Manual never turns the checks off, so a mode another client stores later
        // is the one in force.
        for background in [true, false] {
            assert!(!needs_background_checks(Mode::Manual, background));
        }
        for mode in [Mode::Automatic, Mode::Download] {
            assert!(needs_background_checks(mode, false));
            assert!(!needs_background_checks(mode, true));
            assert_eq!(mode_in_force(mode, true), mode);
        }
    }
}
