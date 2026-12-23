use super::{
    BraveKey, DEFAULT_CREDENTIAL_ENV, FieldState, SearchDraft, SearchView, edit_request,
    from_snapshot,
};
use crate::{
    arcade::{self, Palette, Tone},
    keyboard_on_tap,
    mobile::{button, column, keyboard_for, scroll},
    provider_key_prompt,
};
use gpui::{
    AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
    rgb,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _,
    button::ButtonVariants as _,
    input::{Input, InputState},
    switch::Switch,
};
use gpui_mobile::KeyboardType;
use ox_desk_core::settings_protocol::{
    self as protocol,
    model::{Outcome, Secret, Snapshot},
};
use ox_host_web::client::{self, PairedClient};
use std::io;

struct Message {
    success: bool,
    text: SharedString,
}

impl Message {
    fn success(text: impl Into<SharedString>) -> Self {
        Self {
            success: true,
            text: text.into(),
        }
    }

    fn error(text: impl Into<SharedString>) -> Self {
        Self {
            success: false,
            text: text.into(),
        }
    }
}

pub(crate) struct WebSearch {
    client: PairedClient,
    view: Option<SearchView>,
    enabled: bool,
    credential_env: Entity<InputState>,
    max_results: Entity<InputState>,
    timeout_seconds: Entity<InputState>,
    message: Option<Message>,
    busy: bool,
    _request: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl WebSearch {
    pub(crate) fn new(client: PairedClient, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let credential_env =
            cx.new(|cx| InputState::new(window, cx).placeholder(DEFAULT_CREDENTIAL_ENV));
        let max_results = cx.new(|cx| InputState::new(window, cx).placeholder("8 (1–20)"));
        let timeout_seconds = cx.new(|cx| InputState::new(window, cx).placeholder("30 (1–120)"));
        let subscriptions = [
            (&credential_env, KeyboardType::Default),
            (&max_results, KeyboardType::NumberPad),
            (&timeout_seconds, KeyboardType::NumberPad),
        ]
        .into_iter()
        .map(|(input, kind)| {
            cx.subscribe_in(input, window, move |_, _, event, window, cx| {
                keyboard_for(kind, event, window, cx);
                cx.notify();
            })
        })
        .collect();
        let mut screen = Self {
            client,
            view: None,
            enabled: false,
            credential_env,
            max_results,
            timeout_seconds,
            message: None,
            busy: false,
            _request: None,
            _subscriptions: subscriptions,
        };
        screen.load(window, cx);
        screen
    }

    pub(crate) fn enabled_state(&self) -> Option<bool> {
        self.view
            .as_ref()
            .filter(|view| view.registry_readable)
            .and_then(|view| view.enabled.editable().copied())
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        let client = self.client.clone();
        let task = cx.background_spawn(async move {
            let runtime = client::runtime()?;
            let request =
                serde_json::to_value(protocol::Request::ReadRows).map_err(io::Error::other)?;
            let reply = runtime.block_on(client.settings(request))?;
            serde_json::from_value::<Snapshot>(reply).map_err(|_| {
                io::Error::other("The host returned an unsupported settings response.")
            })
        });
        self._request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(snapshot) => {
                        let view = from_snapshot(&snapshot);
                        this.fill_inputs(&view, window, cx);
                        this.view = Some(view);
                        if !snapshot.issues.is_empty() {
                            this.message = Some(Message::error(snapshot.issues.join(" ")));
                        }
                    }
                    Err(error) => this.message = Some(Message::error(error.to_string())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn fill_inputs(&mut self, view: &SearchView, window: &mut Window, cx: &mut Context<Self>) {
        self.enabled = view.is_enabled();
        let env_value = view
            .credential_env
            .editable()
            .and_then(|value| value.clone())
            .unwrap_or_default();
        let max_value = view
            .max_results
            .editable()
            .and_then(|value| value.map(|n| n.to_string()))
            .unwrap_or_default();
        let timeout_value = view
            .timeout_seconds
            .editable()
            .and_then(|value| value.map(|n| n.to_string()))
            .unwrap_or_default();
        self.credential_env
            .update(cx, |input, cx| input.set_value(env_value, window, cx));
        self.max_results
            .update(cx, |input, cx| input.set_value(max_value, window, cx));
        self.timeout_seconds
            .update(cx, |input, cx| input.set_value(timeout_value, window, cx));
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(view) = self.view.as_ref() else {
            return;
        };
        let credential_env = self.credential_env.read(cx).value().to_string();
        let max_results = self.max_results.read(cx).value().to_string();
        let timeout_seconds = self.timeout_seconds.read(cx).value().to_string();
        let request = match edit_request(
            view,
            SearchDraft {
                enabled: self.enabled,
                credential_env: &credential_env,
                max_results: &max_results,
                timeout_seconds: &timeout_seconds,
            },
        ) {
            Ok(request) => request,
            Err(error) => {
                self.message = Some(Message::error(error));
                cx.notify();
                return;
            }
        };
        window.blur(cx);
        self.submit(
            request,
            "Saved web search settings on the host.".into(),
            window,
            cx,
        );
    }

    fn prompt_key(&mut self, key: BraveKey, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || !key.configured {
            return;
        }
        let Some(revision) = self
            .view
            .as_ref()
            .map(|view| view.keys_revision.clone())
            .filter(|rev| !rev.is_empty())
        else {
            return;
        };
        let title = format!("{} for Brave Search", key.action());
        let mut detail = format!("{} · {}", key.name, key.scope);
        if let Some(scope) = &key.replaces_scope {
            detail.push_str(&format!("\n\nThis replaces the key saved for {scope}."));
        }
        window.blur(cx);
        let prompt = match provider_key_prompt::open(&title, &detail) {
            Ok(prompt) => prompt,
            Err(error) => {
                self.message = Some(Message::error(error.to_string()));
                cx.notify();
                return;
            }
        };
        self.busy = true;
        self.message = None;
        self._request = Some(cx.spawn_in(window, async move |this, cx| {
            let value = prompt.result().await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                if let Some(value) = value {
                    this.save_key(revision, key, value, window, cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn save_key(
        &mut self,
        revision: String,
        key: BraveKey,
        value: Secret,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = value.expose();
        if text.is_empty() || text.len() > 8192 || !text.bytes().all(|byte| byte.is_ascii_graphic())
        {
            self.message = Some(Message::error(
                "Enter an API key without spaces or line breaks.",
            ));
            return;
        }
        let request = protocol::Request::EditKey {
            revision,
            name: key.name,
            scope: key.scope,
            value: Some(value),
        };
        self.submit(
            request,
            "Brave Search API key saved on the host.".into(),
            window,
            cx,
        );
    }

    fn remove_key(&mut self, key: BraveKey, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || !key.saved {
            return;
        }
        let Some(revision) = self
            .view
            .as_ref()
            .map(|view| view.keys_revision.clone())
            .filter(|rev| !rev.is_empty())
        else {
            return;
        };
        let notice = if key.environment {
            format!(
                "Brave Search saved key removed. The environment key {} remains on the host.",
                key.name
            )
        } else {
            "Brave Search saved key removed from the host.".into()
        };
        let request = protocol::Request::EditKey {
            revision,
            name: key.name,
            scope: key.scope,
            value: None,
        };
        self.submit(request, notice, window, cx);
    }

    fn submit(
        &mut self,
        request: protocol::Request,
        success: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let client = self.client.clone();
        self.busy = true;
        self.message = None;
        let task = cx.background_spawn(async move {
            let runtime = client::runtime()?;
            let request = serde_json::to_value(request).map_err(io::Error::other)?;
            let reply = runtime.block_on(client.settings(request))?;
            serde_json::from_value::<Outcome>(reply).map_err(|_| {
                io::Error::other("The host returned an unsupported settings response.")
            })
        });
        self._request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(Outcome::Applied) => {
                        this.message = Some(Message::success(success));
                        this.load(window, cx);
                    }
                    Ok(Outcome::ChangedOnDisk { .. }) => {
                        this.message = Some(Message::error(
                            "Settings changed on the host. Review the refreshed values before saving again.",
                        ));
                        this.load(window, cx);
                    }
                    Err(error) => {
                        this.message = Some(Message::error(error.to_string()));
                        cx.notify();
                    }
                }
            });
        }));
        cx.notify();
    }

    fn key_card(&self, view: &SearchView, cx: &mut Context<Self>) -> gpui::Div {
        let palette = Palette::get(cx);
        let mono = cx.theme().mono_font_family.clone();
        let Some(key) = view.key.clone() else {
            return arcade::card(palette)
                .child(arcade::eyebrow(palette, Tone::Muted, "BRAVE API KEY", cx))
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(palette.muted))
                        .child(format!(
                            "Enable and save Brave Search to store {} on the host.",
                            view.effective_env_name()
                        )),
                );
        };
        let (tone, pill) = match (key.configured, key.environment, key.saved) {
            (false, _, true) => (Tone::Warning, "SAVED · INACTIVE"),
            (false, _, false) => (Tone::Muted, "INACTIVE"),
            (_, true, true) => (Tone::Warning, "ENV OVERRIDE"),
            (_, true, false) => (Tone::Accent, "ENV KEY"),
            (_, false, true) => (Tone::Success, "SAVED"),
            _ => (Tone::Muted, "NOT SET"),
        };
        let save_key = key.clone();
        let remove_key = key.clone();
        let mut actions = div().flex().flex_wrap().gap_2();
        if key.configured {
            actions = actions.child(
                button("web-search-save-key", key.action())
                    .flex_1()
                    .disabled(self.busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        this.prompt_key(save_key.clone(), window, cx);
                    })),
            );
        }
        if key.saved {
            actions = actions.child(
                button("web-search-remove-key", "Remove saved key")
                    .danger()
                    .disabled(self.busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
                        this.remove_key(remove_key.clone(), window, cx);
                    })),
            );
        }
        arcade::card(palette)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .min_w_0()
                    .child(arcade::eyebrow(palette, Tone::Accent, "BRAVE API KEY", cx))
                    .child(arcade::status_pill(palette, tone, pill, cx)),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(mono)
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child(format!("{} · {}", key.name, key.scope)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child(key.status()),
            )
            .when(key.configured || key.saved, |card| card.child(actions))
    }
}

impl Render for WebSearch {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let busy = self.busy;
        let mut view = scroll("web-search")
            .child(
                arcade::card(palette)
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child(
                                "Configure Brave Search on this host for agents. API keys stay on the host.",
                            ),
                    )
                    .child(
                        button(
                            "refresh-web-search",
                            if busy { "Loading…" } else { "Refresh" },
                        )
                        .w_full()
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            this.message = None;
                            this.load(window, cx);
                        })),
                    ),
            )
            .when_some(self.message.as_ref(), |view, message| {
                view.child(arcade::banner_dismiss(
                    palette,
                    if message.success {
                        Tone::Success
                    } else {
                        Tone::Error
                    },
                    if message.success {
                        "SAVED"
                    } else {
                        "WEB SEARCH"
                    },
                    message.text.clone(),
                    "dismiss-web-search-message",
                    cx.listener(|this, _, _, cx| {
                        this.message = None;
                        cx.notify();
                    }),
                    cx,
                ))
            });

        let Some(search) = self.view.clone() else {
            if busy {
                view = view.child(arcade::banner(
                    palette,
                    Tone::Accent,
                    "LOADING",
                    "Reading web search settings from the host…",
                    cx,
                ));
            }
            return view;
        };

        if !search.registry_readable {
            return view.child(arcade::banner(
                palette,
                Tone::Error,
                "REGISTRY UNREADABLE",
                "The host could not read its provider registry. Correct it on the host, then refresh.",
                cx,
            ));
        }

        let env_focus = self.credential_env.read(cx).focus_handle(cx);
        let max_focus = self.max_results.read(cx).focus_handle(cx);
        let timeout_focus = self.timeout_seconds.read(cx).focus_handle(cx);

        let mut form =
            arcade::card(palette).child(arcade::section_rule(palette, "BRAVE SEARCH", cx));
        if matches!(search.enabled, FieldState::Editable(_)) {
            form = form.child(
                div()
                    .flex()
                    .items_center()
                    .min_h(px(arcade::TOUCH_TARGET))
                    .child(
                        Switch::new("web-search-enabled")
                            .label("Enable Brave Search")
                            .checked(self.enabled)
                            .disabled(busy)
                            .on_change(cx.listener(|this, enabled: &bool, _, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                this.enabled = *enabled;
                                cx.notify();
                            })),
                    ),
            );
        } else {
            form = form.child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child("Brave Search enablement stays private on the host."),
            );
        }

        if matches!(search.credential_env, FieldState::Editable(_)) {
            form = form.child(
                column()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child("Key environment variable"),
                    )
                    .child(keyboard_on_tap(
                        Input::new(&self.credential_env)
                            .min_h(px(arcade::TOUCH_TARGET))
                            .disabled(busy),
                        env_focus,
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child("Defaults to BRAVE_SEARCH_API_KEY."),
                    ),
            );
        } else {
            form = form.child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child("Key environment variable stays private on the host."),
            );
        }

        if matches!(search.max_results, FieldState::Editable(_)) {
            form = form.child(
                column()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child("Maximum results (1–20)"),
                    )
                    .child(keyboard_on_tap(
                        Input::new(&self.max_results)
                            .min_h(px(arcade::TOUCH_TARGET))
                            .disabled(busy),
                        max_focus,
                    )),
            );
        } else {
            form = form.child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child("Maximum results stays private on the host."),
            );
        }

        if matches!(search.timeout_seconds, FieldState::Editable(_)) {
            form = form.child(
                column()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child("Timeout in seconds (1–120)"),
                    )
                    .child(keyboard_on_tap(
                        Input::new(&self.timeout_seconds)
                            .min_h(px(arcade::TOUCH_TARGET))
                            .disabled(busy),
                        timeout_focus,
                    )),
            );
        } else {
            form = form.child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child("Timeout stays private on the host."),
            );
        }

        form = form.child(
            arcade::primary_keycap(
                button(
                    "save-web-search",
                    if busy { "Saving…" } else { "Save web search" },
                ),
                palette,
            )
            .w_full()
            .disabled(busy)
            .on_click(cx.listener(|this, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                this.save(window, cx);
            })),
        );

        view.child(form).child(self.key_card(&search, cx))
    }
}
