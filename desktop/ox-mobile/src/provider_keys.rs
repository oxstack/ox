//! Provider API keys for a paired OX Mobile host.
//!
//! This uses the same allowlisted `ReadRows` snapshot and signed `EditKey`
//! request as OX Desktop. The host reports only whether a provider has a key;
//! a saved value never comes back to the phone.
use crate::keyboard_on_tap;
use gpui::{
    AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, prelude::FluentBuilder, px,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _,
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
};
use ox_desk_core::settings_protocol::{
    self as protocol,
    model::{Cell, Key, Outcome, Snapshot, Values},
};
use ox_host_web::client::{self, PairedClient};
use std::io;

pub(crate) struct ProviderKeys {
    client: PairedClient,
    rows: Vec<Row>,
    revision: String,
    inputs: Vec<Entity<InputState>>,
    subscriptions: Vec<Subscription>,
    message: Option<Message>,
    busy: bool,
    request: Option<Task<()>>,
}

struct Row {
    label: String,
    detail: String,
    name: String,
    scope: String,
    configured: bool,
    saved: bool,
    environment: bool,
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

    fn action(&self) -> &'static str {
        if self.saved {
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
    pub(crate) fn new(client: PairedClient, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            client,
            rows: Vec::new(),
            revision: String::new(),
            inputs: Vec::new(),
            subscriptions: Vec::new(),
            message: None,
            busy: false,
            request: None,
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
                        let rows = direct(&snapshot);
                        let issues = snapshot.issues.join(" ");
                        this.set_rows(rows, window, cx);
                        if !issues.is_empty() {
                            this.message = Some(Message::error(issues));
                        }
                    }
                    Err(error) => this.message = Some(Message::error(error.to_string())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn set_rows(&mut self, rows: Vec<Row>, window: &mut Window, cx: &mut Context<Self>) {
        let previous = std::mem::take(&mut self.rows);
        let mut inputs = std::mem::take(&mut self.inputs);
        let mut previous: Vec<_> = previous
            .into_iter()
            .zip(inputs.drain(..))
            .map(Some)
            .collect();
        self.inputs = rows
            .iter()
            .map(|row| {
                let existing = previous.iter_mut().find(|slot| {
                    slot.as_ref()
                        .is_some_and(|(old, _)| old.name == row.name && old.scope == row.scope)
                });
                match existing {
                    Some(slot) => slot.take().expect("matched provider key field").1,
                    None => cx.new(|cx| {
                        InputState::new(window, cx)
                            .masked(true)
                            .placeholder("API key")
                    }),
                }
            })
            .collect();
        self.rows = rows;
        self.subscriptions.clear();
        self.subscriptions.extend(self.inputs.iter().map(|input| {
            cx.subscribe_in(input, window, |_, _, event, _, cx| {
                keyboard(event);
                cx.notify();
            })
        }));
        cx.notify();
    }

    fn save(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let (Some(row), Some(input)) = (self.rows.get(index), self.inputs.get(index)) else {
            return;
        };
        let value = input.read(cx).value().to_string();
        if value.is_empty() {
            return;
        }
        let request = protocol::Request::EditKey {
            revision: self.revision.clone(),
            name: row.name.clone(),
            scope: row.scope.clone(),
            value: Some(protocol::model::Secret::from(value)),
        };
        let label = row.label.clone();
        let client = self.client.clone();
        self.busy = true;
        self.message = None;
        window.blur(cx);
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
                        if let Some(input) = this.inputs.get(index) {
                            input.update(cx, |input, cx| input.set_value("", window, cx));
                        }
                        this.message =
                            Some(Message::success(format!("{label} key saved on the host.")));
                        this.load(window, cx);
                    }
                    Ok(Outcome::ChangedOnDisk { .. }) => {
                        this.message = Some(Message::error(
                            "Settings changed on the host. Review the refreshed list before saving again.",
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

/// The API providers in the host's registry, in file order. Search settings and
/// subscription accounts are not direct providers.
fn direct(snapshot: &Snapshot) -> Vec<Row> {
    let names = direct_names(snapshot);
    snapshot
        .credentials
        .iter()
        .filter_map(|credential| {
            let mut matches = names.iter().filter(|(_, name)| *name == credential.name);
            let (provider, _) = matches.next()?;
            // One environment name may serve more than one endpoint. Show each
            // canonical host destination once and use its name when ambiguous.
            let label = if matches.next().is_some() || !credential.configured {
                credential.name.clone()
            } else {
                provider.clone()
            };
            Some(Row {
                label,
                detail: format!("{} · {}", credential.name, credential.scope),
                name: credential.name.clone(),
                scope: credential.scope.clone(),
                configured: credential.configured,
                saved: credential.saved,
                environment: credential.environment,
            })
        })
        .collect()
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
                    name.to_owned(),
                ));
            }
        }
    }
    if let Some(legacy) = &snapshot.legacy
        && let Some(name) = text(&legacy.fields, Key::CredentialEnv)
    {
        names.push((
            text(&legacy.fields, Key::Name)
                .unwrap_or(&legacy.id)
                .to_owned(),
            name.to_owned(),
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

fn keyboard(event: &InputEvent) {
    match event {
        InputEvent::Focus => gpui_mobile::show_keyboard(),
        InputEvent::Blur => gpui_mobile::hide_keyboard(),
        _ => {}
    }
}

impl Render for ProviderKeys {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        scroll("provider-keys")
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Keys stay on the host. This phone never stores or shows a saved key."),
            )
            .when_some(self.message.as_ref(), |view, message| {
                view.child(
                    div()
                        .text_sm()
                        .text_color(if message.success {
                            cx.theme().success
                        } else {
                            cx.theme().danger
                        })
                        .child(message.text.clone()),
                )
            })
            .child(
                button(
                    "refresh-provider-keys",
                    if self.busy { "Loading…" } else { "Refresh" },
                )
                .disabled(self.busy)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.message = None;
                    this.load(window, cx);
                })),
            )
            .when(
                !self.busy && self.rows.is_empty() && self.message.is_none(),
                |view| view.child("Configure a direct provider on the host to add its API key."),
            )
            .children(self.rows.iter().enumerate().map(|(index, row)| {
                let mut card = column()
                    .p_2()
                    .rounded_md()
                    .bg(cx.theme().secondary)
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(row.label.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(row.detail.clone()),
                    )
                    .child(div().text_sm().child(row.status()));
                if row.configured
                    && let Some(input) = self.inputs.get(index)
                {
                    card = card
                        .child(keyboard_on_tap(
                            Input::new(input).disabled(self.busy),
                            input.read(cx).focus_handle(cx),
                        ))
                        .child(
                            button(
                                ("save-provider-key", index),
                                if self.busy { "Saving…" } else { row.action() },
                            )
                            .primary()
                            .disabled(self.busy || input.read(cx).value().is_empty())
                            .on_click(
                                cx.listener(move |this, _, window, cx| {
                                    this.save(index, window, cx)
                                }),
                            ),
                        );
                }
                card
            }))
    }
}

fn column() -> gpui::Div {
    div().flex().flex_col().min_h_0().gap_2()
}

fn scroll(id: &'static str) -> gpui::Stateful<gpui::Div> {
    column().id(id).flex_1().overflow_y_scroll()
}

fn button(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id).label(label).h(px(44.))
}
