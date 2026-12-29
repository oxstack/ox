//! Provider and Brave Search API keys for a paired OX Mobile host.
//!
//! This uses the same allowlisted `ReadRows` snapshot and signed `EditKey`
//! request as OX Desktop. The host reports key status and destinations. A
//! saved value never comes back to the phone.
use crate::{
    arcade::{self, Palette, Tone},
    provider_key_prompt,
};
use gpui::{
    AppContext as _, Context, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task,
    Window, div, prelude::FluentBuilder, px, rgb,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _,
    button::{Button, ButtonVariants as _},
};
use ox_desk_core::settings_protocol::{
    self as protocol,
    model::{Cell, Key, Outcome, Secret, Snapshot, Values},
};
use ox_host_web::client::{self, PairedClient};
use std::io;

pub(crate) struct ProviderKeys {
    client: PairedClient,
    rows: Vec<Row>,
    revision: String,
    message: Option<Message>,
    busy: bool,
    request: Option<Task<()>>,
    /// The key variable a provider asked for. Its prompt opens once the host
    /// has said where that key goes.
    wanted: Option<String>,
}

/// The person wants to add the provider that would use a key.
pub(crate) struct OpenProviders;

impl EventEmitter<OpenProviders> for ProviderKeys {}

struct Row {
    label: String,
    detail: String,
    name: String,
    scope: String,
    configured: bool,
    saved: bool,
    environment: bool,
    replaces_scope: Option<String>,
}

#[derive(Clone)]
struct KeyTarget {
    revision: String,
    name: String,
    scope: String,
}

impl Row {
    fn status(&self) -> &'static str {
        match (self.configured, self.environment, self.saved) {
            (false, _, true) => "Saved · configure this endpoint on the host to use the key",
            (false, _, false) => "Inactive destination",
            (_, true, true) => "Environment key overrides saved key",
            (_, true, false) => "Using environment key",
            (_, false, true) => "Saved key configured",
            _ => "No key configured",
        }
    }

    fn badge(&self) -> (Tone, &'static str) {
        match (self.configured, self.environment, self.saved) {
            (false, _, true) => (Tone::Warning, "SAVED · INACTIVE"),
            (false, _, false) => (Tone::Muted, "INACTIVE"),
            (_, true, true) => (Tone::Warning, "ENV OVERRIDE"),
            (_, true, false) => (Tone::Accent, "ENV KEY"),
            (_, false, true) => (Tone::Success, "SAVED"),
            _ => (Tone::Muted, "NOT SET"),
        }
    }

    fn action(&self) -> &'static str {
        if self.saved || self.replaces_scope.is_some() {
            "Replace key"
        } else {
            "Save key"
        }
    }
}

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

impl ProviderKeys {
    pub(crate) fn new(
        client: PairedClient,
        wanted: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self {
            client,
            rows: Vec::new(),
            revision: String::new(),
            message: None,
            busy: false,
            request: None,
            wanted,
        };
        view.load(window, cx);
        view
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
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(snapshot) => {
                        this.revision.clone_from(&snapshot.revisions.keys);
                        this.rows = credentials(&snapshot);
                        let issues = snapshot.issues.join(" ");
                        if !issues.is_empty() {
                            this.message = Some(Message::error(issues));
                        }
                        if let Some(name) = this.wanted.take()
                            && let Some(target) =
                                only_destination(&this.rows, &name).map(|row| this.target(row))
                        {
                            this.prompt(target, window, cx);
                        }
                    }
                    Err(error) => this.message = Some(Message::error(error.to_string())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn target(&self, row: &Row) -> KeyTarget {
        KeyTarget {
            revision: self.revision.clone(),
            name: row.name.clone(),
            scope: row.scope.clone(),
        }
    }

    fn destination(&self, target: &KeyTarget) -> Option<&Row> {
        if target.revision != self.revision {
            return None;
        }
        self.rows
            .iter()
            .find(|row| row.name == target.name && row.scope == target.scope)
    }

    fn prompt(&mut self, target: KeyTarget, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(row) = self.destination(&target).filter(|row| row.configured) else {
            return;
        };
        let title = format!("{} for {}", row.action(), row.label);
        let mut detail = row.detail.clone();
        if let Some(scope) = &row.replaces_scope {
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
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let value = prompt.result().await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                if let Some(value) = value {
                    this.save(target, value, window, cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn save(
        &mut self,
        target: KeyTarget,
        value: Secret,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.destination(&target).filter(|row| row.configured) else {
            self.message = Some(Message::error(
                "Provider settings changed. Refresh before saving.",
            ));
            return;
        };
        let text = value.expose();
        if text.is_empty() || text.len() > 8192 || !text.bytes().all(|byte| byte.is_ascii_graphic())
        {
            self.message = Some(Message::error(
                "Enter an API key without spaces or line breaks.",
            ));
            return;
        }
        let label = row.label.clone();
        let request = protocol::Request::EditKey {
            revision: target.revision,
            name: target.name,
            scope: target.scope,
            value: Some(value),
        };
        self.edit(
            request,
            format!("{label} key saved on the host."),
            window,
            cx,
        );
    }

    fn remove(&mut self, target: KeyTarget, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(row) = self.destination(&target).filter(|row| row.saved) else {
            self.message = Some(Message::error(
                "Provider settings changed. Review the refreshed list before removing a key.",
            ));
            self.load(window, cx);
            return;
        };
        let success = if row.environment {
            format!(
                "{} saved key removed. The environment key {} remains on the host.",
                row.label, row.name
            )
        } else {
            format!("{} saved key removed from the host.", row.label)
        };
        let request = protocol::Request::EditKey {
            revision: target.revision,
            name: target.name,
            scope: target.scope,
            value: None,
        };
        self.edit(request, success, window, cx);
    }

    /// One signed `EditKey` result path for both saving a value and removing
    /// one with `value: None`. A `Some` value still comes only from the secure
    /// native prompt.
    fn edit(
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
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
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
                            "Settings changed on the host. Review the refreshed list before trying again.",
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
}

const BRAVE_SCOPE: &str = "https://api.search.brave.com/";

fn credentials(snapshot: &Snapshot) -> Vec<Row> {
    let names = direct_names(snapshot);
    let brave_key = snapshot
        .registry
        .as_ref()
        .map(|registry| crate::web_search::search_credential_env(&registry.search));
    snapshot
        .credentials
        .iter()
        .filter_map(|credential| {
            let label =
                if credential.scope == BRAVE_SCOPE && brave_key == Some(credential.name.as_str()) {
                    "Brave Search".to_owned()
                } else {
                    let mut matches = names.iter().filter(|(_, name)| *name == credential.name);
                    let (provider, _) = matches.next()?;
                    // One environment name may serve several endpoints. Show each
                    // canonical host destination once and use its name when ambiguous.
                    if matches.next().is_some() || !credential.configured {
                        credential.name.clone()
                    } else {
                        provider.clone()
                    }
                };
            Some(Row {
                label,
                detail: format!("{} · {}", credential.name, display_scope(&credential.scope)),
                name: credential.name.clone(),
                scope: credential.scope.clone(),
                configured: credential.configured,
                saved: credential.saved,
                environment: credential.environment,
                replaces_scope: snapshot
                    .credentials
                    .iter()
                    .find(|saved| {
                        saved.saved
                            && saved.name == credential.name
                            && saved.scope != credential.scope
                    })
                    .map(|saved| display_scope(&saved.scope).to_owned()),
            })
        })
        .collect()
}

/// The one endpoint that uses this key. With several, the person chooses.
fn only_destination<'a>(rows: &'a [Row], name: &str) -> Option<&'a Row> {
    let mut matches = rows.iter().filter(|row| row.configured && row.name == name);
    matches.next().filter(|_| matches.next().is_none())
}

fn display_scope(scope: &str) -> &str {
    scope.split_once('?').map_or(scope, |(url, _)| url)
}

fn direct_names(snapshot: &Snapshot) -> Vec<(String, String)> {
    let mut names = Vec::new();
    if let Some(registry) = &snapshot.registry {
        for provider in &registry.providers {
            if let Some(name) = text(&provider.fields, Key::CredentialEnv) {
                names.push((
                    text(&provider.fields, Key::Name)
                        .unwrap_or(&provider.id)
                        .to_owned(),
                    name.trim().to_owned(),
                ));
            }
        }
    }
    if snapshot.revisions.registry.is_empty()
        && let Some(legacy) = &snapshot.legacy
        && let Some(name) = text(&legacy.fields, Key::CredentialEnv)
    {
        names.push((
            text(&legacy.fields, Key::Name)
                .unwrap_or(&legacy.id)
                .to_owned(),
            name.trim().to_owned(),
        ));
    }
    names
}

fn text(fields: &Values, key: Key) -> Option<&str> {
    match fields.get(&key)? {
        Cell::Text(text) => Some(text),
        _ => None,
    }
}

impl Render for ProviderKeys {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let mono = cx.theme().mono_font_family.clone();
        scroll("provider-keys")
            .child(
                arcade::card(palette)
                    .child(div().text_sm().text_color(rgb(palette.muted)).child(
                        "Keys stay on the host. This phone never stores or shows a saved key.",
                    ))
                    .child(
                        button(
                            "refresh-provider-keys",
                            if self.busy { "Loading…" } else { "Refresh" },
                        )
                        .w_full()
                        .disabled(self.busy)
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
                        "UPDATED"
                    } else {
                        "KEY ERROR"
                    },
                    message.text.clone(),
                    "dismiss-provider-keys-message",
                    cx.listener(|this, _, _, cx| {
                        this.message = None;
                        cx.notify();
                    }),
                    cx,
                ))
            })
            .when(self.busy && self.rows.is_empty(), |view| {
                view.child(arcade::banner(
                    palette,
                    Tone::Accent,
                    "LOADING",
                    "Reading API key status from the host…",
                    cx,
                ))
            })
            .when(
                !self.busy && self.rows.is_empty() && self.message.is_none(),
                |view| {
                    view.child(arcade::banner(
                        palette,
                        Tone::Muted,
                        "NO KEYS NEEDED YET",
                        "A provider that names a key variable gets a row here. Web search adds one for Brave Search.",
                        cx,
                    ))
                    .child(
                        button("open-providers-for-key", "Open Providers")
                            .w_full()
                            .on_click(cx.listener(|_, _, _, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                cx.emit(OpenProviders);
                            })),
                    )
                },
            )
            .when(!self.rows.is_empty(), |view| {
                view.child(arcade::section_rule(
                    palette,
                    format!("DESTINATIONS · {}", self.rows.len()),
                    cx,
                ))
            })
            .children(self.rows.iter().enumerate().map(|(index, row)| {
                let (tone, pill) = row.badge();
                let mut card = arcade::card(palette)
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(palette.fg))
                                    .child(row.label.clone()),
                            )
                            .child(arcade::status_pill(palette, tone, pill, cx)),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(row.detail.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(row.status()),
                    );
                let target = self.target(row);
                if row.configured || row.saved {
                    let mut actions = div().flex().flex_wrap().gap_2();
                    if row.configured {
                        let save_target = target.clone();
                        actions = actions.child(
                            button(("save-provider-key", index), row.action())
                                .flex_1()
                                .disabled(self.busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    this.prompt(save_target.clone(), window, cx)
                                })),
                        );
                    }
                    if row.saved {
                        actions = actions.child(
                            button(("remove-provider-key", index), "Remove saved key")
                                .danger()
                                .disabled(self.busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
                                    this.remove(target.clone(), window, cx)
                                })),
                        );
                    }
                    card = card.child(actions);
                }
                card
            }))
    }
}

fn scroll(id: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap_2()
        .overflow_y_scroll()
}

fn button(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id)
        .label(label)
        .min_h(px(arcade::TOUCH_TARGET))
        .flex_shrink_0()
}
