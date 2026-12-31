//! A paired host owns its file preview policy. A saved setting can reopen only
//! the exact sheet that requested it.
use super::{Mobile, Screen, button};
use crate::{
    arcade::{self, Palette, Tone},
    file_preview::{PreviewBinding, PreviewHost},
};
use gpui::{
    AnyElement, AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Task,
    Window, div, px, rgb,
};
use gpui_component::{Disableable as _, switch::Switch};
use ox_desk_core::settings_protocol::{
    workspace_preview::{self, Status},
    worktree_hooks,
};

#[derive(Default)]
pub(super) struct Access {
    pub(super) status: Option<Status>,
    error: Option<String>,
    request: Option<Task<()>>,
    saved: bool,
    pub(super) hooks_status: Option<worktree_hooks::Status>,
    hooks_error: Option<String>,
    hooks_request: Option<Task<()>>,
    hooks_saved: bool,
    generation: u64,
}

impl Access {
    pub(super) fn reset(&mut self) {
        *self = Self {
            generation: self.generation.wrapping_add(1),
            ..Self::default()
        };
    }

    pub(super) fn busy(&self) -> bool {
        self.request.is_some()
    }
}

impl Mobile {
    fn preview_host(&self) -> Option<PreviewHost> {
        Some(PreviewHost {
            origin: self.origin.clone(),
            pairing: self.pairing.clone(),
            credential: self.client.as_ref()?.local_pairing_id().to_owned(),
        })
    }

    pub(super) fn preview_binding(&self) -> Option<PreviewBinding> {
        Some(PreviewBinding {
            host: self.preview_host()?,
            scope: self.scope.clone()?,
            thread: self.owner()?.to_owned(),
        })
    }

    pub(super) fn refresh_preview_access(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.send_preview_access(None, None, window, cx);
        self.send_worktree_hooks_access(None, window, cx);
    }

    pub(super) fn enable_for_preview(
        &mut self,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .file_preview
            .blocked_link(generation, self.preview_binding().as_ref())
            .is_some()
        {
            self.send_preview_access(Some(true), Some(generation), window, cx);
        }
    }

    fn send_preview_access(
        &mut self,
        enabled: Option<bool>,
        sheet: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((client, host)) = self.client.clone().zip(self.preview_host()) else {
            return;
        };
        if self.preview_access.busy() {
            return;
        }
        self.preview_access.saved = false;
        self.preview_access.error = None;
        let generation = self.preview_access.generation;
        let result = cx.background_spawn(async move {
            let runtime = ox_host_web::client::runtime()?;
            let response =
                runtime.block_on(client.settings(workspace_preview::request(enabled)))?;
            workspace_preview::parse_reply(response)
        });
        self.preview_access.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = result.await;
            let _ = this.update_in(cx, |app, window, cx| {
                if app.preview_host().as_ref() != Some(&host)
                    || app.preview_access.generation != generation
                {
                    return;
                }
                app.preview_access.request = None;
                app.finish_preview_access(result, enabled, sheet, window, cx);
            });
        }));
        cx.notify();
    }

    fn finish_preview_access(
        &mut self,
        result: std::io::Result<Status>,
        enabled: Option<bool>,
        sheet: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let retry = sheet.and_then(|generation| {
            let link = self
                .file_preview
                .blocked_link(generation, self.preview_binding().as_ref())?;
            Some((generation, link.clone()))
        });
        let message = match result {
            Ok(status) => {
                self.preview_access.status = Some(status);
                if enabled.is_some_and(|enabled| status.configured != enabled) {
                    Some("The host did not save the requested preview setting. Try again.".into())
                } else {
                    self.preview_access.saved = enabled.is_some();
                    if let Some((_, file)) = retry.as_ref() && status.enabled() {
                        self.open_file_preview(file.clone(), window, cx);
                    }
                    None
                }
            }
            Err(err) if matches!(err.kind(), std::io::ErrorKind::InvalidInput | std::io::ErrorKind::Unsupported) =>
                Some("Update OX on this host to change preview access here, or set allow_outside_workspace_preview under [host] in its codeox.toml.".to_owned()),
            Err(err) => Some(err.to_string()),
        };
        if let (Some((sheet, _)), Some(message)) = (retry, message.as_ref()) {
            self.file_preview.enable_failed(sheet, message.clone());
        }
        self.preview_access.error = message;
        cx.notify();
    }

    pub(super) fn outside_preview_setting(&self, cx: &Context<Self>) -> AnyElement {
        let p = Palette::get(cx);
        let state = &self.preview_access;
        let host = self.preview_host();
        let busy = state.busy();
        let mut card = arcade::card(p).gap_2();
        if let Some(status) = state.status {
            let toggle = Switch::new("outside-workspace-previews")
                .label("Allow previews outside workspaces")
                .checked(status.configured)
                .disabled(busy || host.is_none())
                .on_change(cx.listener(move |app, enabled: &bool, window, cx| {
                    if host.is_some()
                        && app.preview_host() == host
                        && app.screen == Screen::Settings
                    {
                        app.send_preview_access(Some(*enabled), None, window, cx);
                    }
                }));
            #[cfg(all(
                feature = "paired-terminal-smoke",
                any(
                    all(target_os = "ios", target_abi = "sim"),
                    all(target_os = "android", debug_assertions)
                )
            ))]
            let toggle = super::preview_smoke::tap_when_ready(
                toggle,
                super::preview_smoke::Stage::Disable,
                status.configured && !busy,
            );
            card = card
                .child(
                    div()
                        .flex()
                        .items_center()
                        .min_h(px(arcade::TOUCH_TARGET))
                        .child(toggle),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child(if status.environment {
                            "The host environment also enables these previews."
                        } else {
                            "Applies to file links opened from conversations on this host."
                        }),
                );
            if busy || state.saved {
                card = card.child(div().text_xs().text_color(rgb(p.muted)).child(if busy {
                    "Updating host setting…"
                } else {
                    "Saved on this host."
                }));
            }
        } else {
            card = card.child("Previews outside workspaces");
            if busy {
                card = card.child("Reading host setting…");
            } else if self.client.is_none() {
                card = card.child("Connect to this host to change preview access.");
            }
        }
        if let Some(error) = &state.error {
            card = card.child(arcade::banner(
                p,
                Tone::Warning,
                "PREVIEW ACCESS",
                error.clone(),
                cx,
            ));
        }
        if !busy && self.client.is_some() && (state.error.is_some() || state.status.is_none()) {
            let host = self.preview_host();
            card = card.child(
                button("outside-preview-read", "Refresh").on_click(cx.listener(
                    move |app, _, window, cx| {
                        if app.preview_host() == host && app.screen == Screen::Settings {
                            app.refresh_preview_access(window, cx);
                        }
                    },
                )),
            );
        }
        card.into_any_element()
    }

    fn send_worktree_hooks_access(
        &mut self,
        enabled: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((client, host)) = self.client.clone().zip(self.preview_host()) else {
            return;
        };
        if self.preview_access.hooks_request.is_some() {
            return;
        }
        self.preview_access.hooks_saved = false;
        self.preview_access.hooks_error = None;
        let generation = self.preview_access.generation;
        let result = cx.background_spawn(async move {
            let runtime = ox_host_web::client::runtime()?;
            let response = runtime.block_on(client.settings(worktree_hooks::request(enabled)))?;
            worktree_hooks::parse_reply(response)
        });
        self.preview_access.hooks_request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = result.await;
            let _ = this.update_in(cx, |app, _, cx| {
                if app.preview_host().as_ref() != Some(&host)
                    || app.preview_access.generation != generation
                {
                    return;
                }
                app.preview_access.hooks_request = None;
                app.preview_access.hooks_error = match result {
                    Ok(status) => {
                        app.preview_access.hooks_status = Some(status);
                        if enabled.is_some_and(|wanted| status.configured != wanted) {
                            Some(
                                "The host did not save the requested worktree hooks setting."
                                    .into(),
                            )
                        } else {
                            app.preview_access.hooks_saved = enabled.is_some();
                            None
                        }
                    }
                    Err(err)
                        if matches!(
                            err.kind(),
                            std::io::ErrorKind::InvalidInput | std::io::ErrorKind::Unsupported
                        ) =>
                    {
                        Some(
                            "Update OX on this host to configure repository worktree hooks here."
                                .into(),
                        )
                    }
                    Err(err) => Some(err.to_string()),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn worktree_hooks_setting(&self, cx: &Context<Self>) -> AnyElement {
        let p = Palette::get(cx);
        let state = &self.preview_access;
        let host = self.preview_host();
        let busy = state.hooks_request.is_some();
        let mut card = arcade::card(p).gap_2();
        if let Some(status) = state.hooks_status {
            let toggle = Switch::new("trust-repo-worktree-hooks")
                .label("Trust repository worktree hooks")
                .checked(status.configured)
                .disabled(busy || host.is_none())
                .on_change(cx.listener(move |app, enabled: &bool, window, cx| {
                    if host.is_some()
                        && app.preview_host() == host
                        && app.screen == Screen::Settings
                    {
                        app.send_worktree_hooks_access(Some(*enabled), window, cx);
                    }
                }));
            card = card
                .child(
                    div()
                        .flex()
                        .items_center()
                        .min_h(px(arcade::TOUCH_TARGET))
                        .child(toggle),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child(if status.environment {
                            "The host environment also trusts repository worktree hooks."
                        } else {
                            "Off by default: setup and cleanup scripts require per-digest SHA-256 approval."
                        }),
                );
            if busy || state.hooks_saved {
                card = card.child(div().text_xs().text_color(rgb(p.muted)).child(if busy {
                    "Updating host setting…"
                } else {
                    "Saved on this host."
                }));
            }
        } else {
            card = card.child("Repository hooks");
            if busy {
                card = card.child("Reading host setting…");
            } else if self.client.is_none() {
                card = card.child("Connect to this host to change worktree hook trust.");
            }
        }
        if let Some(error) = &state.hooks_error {
            card = card.child(arcade::banner(
                p,
                Tone::Warning,
                "WORKTREE HOOKS",
                error.clone(),
                cx,
            ));
        }
        if !busy
            && self.client.is_some()
            && (state.hooks_error.is_some() || state.hooks_status.is_none())
        {
            let host = self.preview_host();
            card = card.child(
                button("worktree-hooks-read", "Refresh").on_click(cx.listener(
                    move |app, _, window, cx| {
                        if app.preview_host() == host && app.screen == Screen::Settings {
                            app.send_worktree_hooks_access(None, window, cx);
                        }
                    },
                )),
            );
        }
        card.into_any_element()
    }
}
