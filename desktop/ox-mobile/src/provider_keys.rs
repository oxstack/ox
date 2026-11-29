//! Provider and Brave Search API keys for a paired OX Mobile host.
//!
//! This uses the same allowlisted `ReadRows` snapshot and signed `EditKey`
//! request as OX Desktop. The host reports key status and destinations. A
//! saved value never comes back to the phone.
use crate::provider_key_prompt;
use gpui::{
    AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder, px,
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
    remove: Option<RemoveTarget>,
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
    replaces_scope: Option<String>,
}

#[derive(Clone)]
struct SaveTarget {
    revision: String,
    name: String,
    scope: String,
}

/// One row's pending confirmation. Everything the confirmation shows and the
/// request it authorizes is captured here, so a stale row, a refreshed
/// revision or a reordered list cannot remove a key the user did not see.
#[derive(Clone, PartialEq, Eq)]
struct RemoveTarget {
    revision: String,
    name: String,
    scope: String,
    label: String,
    detail: String,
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
    pub(crate) fn new(client: PairedClient, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            client,
            rows: Vec::new(),
            revision: String::new(),
            message: None,
            remove: None,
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
        // Rows and their revision are about to change; a confirmation against
        // the old snapshot must not survive the refresh.
        self.remove = None;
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
            let _ = this.update_in(cx, |this, _, cx| {
                this.busy = false;
                match result {
                    Ok(snapshot) => {
                        this.revision.clone_from(&snapshot.revisions.keys);
                        this.rows = credentials(&snapshot);
                        let issues = snapshot.issues.join(" ");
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

    fn destination(&self, target: &SaveTarget) -> Option<&Row> {
        if target.revision != self.revision {
            return None;
        }
        self.rows
            .iter()
            .find(|row| row.configured && row.name == target.name && row.scope == target.scope)
    }

    fn prompt(&mut self, target: SaveTarget, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        // Saving and removing are alternatives for one row; abandon a pending
        // removal confirmation when the user starts a save.
        self.remove = None;
        let Some(row) = self.destination(&target) else {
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
        target: SaveTarget,
        value: Secret,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.destination(&target) else {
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

    fn confirm_remove(&mut self, target: RemoveTarget, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.remove = Some(target);
        self.message = None;
        cx.notify();
    }

    fn cancel_remove(&mut self, target: &RemoveTarget, cx: &mut Context<Self>) {
        if self.busy || self.remove.as_ref() != Some(target) {
            return;
        }
        self.remove = None;
        cx.notify();
    }

    fn remove(&mut self, target: RemoveTarget, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.remove.as_ref() != Some(&target) {
            return;
        }
        // The confirmation is consumed once. Compare the live snapshot again,
        // right before the signed request, so a refresh or a host-side change
        // between the tap and the request cannot remove a row the user did not
        // confirm.
        self.remove = None;
        let current = self.revision == target.revision
            && self.rows.iter().any(|row| {
                row.saved
                    && target.saved
                    && row.name == target.name
                    && row.scope == target.scope
                    && row.label == target.label
                    && row.detail == target.detail
                    && row.configured == target.configured
                    && row.environment == target.environment
            });
        if !current {
            self.message = Some(Message::error(
                "Provider settings changed. Review the refreshed list before removing a key.",
            ));
            self.load(window, cx);
            return;
        }
        let mut success = format!("{} saved key removed from the host.", target.label);
        if target.environment {
            success.push_str(&format!(
                " The environment key {} remains on the host.",
                target.name
            ));
        }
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
        self.remove = None;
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
const DEFAULT_BRAVE_KEY: &str = "BRAVE_SEARCH_API_KEY";

fn credentials(snapshot: &Snapshot) -> Vec<Row> {
    let names = direct_names(snapshot);
    let brave_key = snapshot.registry.as_ref().and_then(|registry| {
        (registry.search.get(&Key::Enabled) == Some(&Cell::Bool(true))).then(|| {
            text(&registry.search, Key::CredentialEnv)
                .map(str::trim)
                .unwrap_or(DEFAULT_BRAVE_KEY)
        })
    });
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
                |view| {
                    view.child(
                        "Configure a provider or Brave Search on the host to add its API key.",
                    )
                },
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
                let pending = self.remove.clone().filter(|target| {
                    target.revision == self.revision
                        && target.name == row.name
                        && target.scope == row.scope
                });
                if let Some(target) = pending {
                    let name = target.name.clone();
                    let cancel_target = target.clone();
                    card = card
                        .child(
                            div()
                                .text_sm()
                                .child(format!("Remove the saved key for {}?", target.label)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(target.detail.clone()),
                        )
                        .when(target.environment, |view| {
                            view.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().danger)
                                    .child(format!(
                                        "An environment key named {name} remains on the host and will keep being used."
                                    )),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    button(("confirm-remove-provider-key", index), "Remove")
                                        .danger()
                                        .disabled(self.busy)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.remove(target.clone(), window, cx)
                                        })),
                                )
                                .child(
                                    button(("cancel-remove-provider-key", index), "Cancel")
                                        .disabled(self.busy)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.cancel_remove(&cancel_target, cx)
                                        })),
                                ),
                        );
                } else {
                    if row.configured {
                        let target = SaveTarget {
                            revision: self.revision.clone(),
                            name: row.name.clone(),
                            scope: row.scope.clone(),
                        };
                        card = card.child(
                            button(("save-provider-key", index), row.action())
                                .primary()
                                .disabled(self.busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.prompt(target.clone(), window, cx)
                                })),
                        );
                    }
                    if row.saved {
                        let target = RemoveTarget {
                            revision: self.revision.clone(),
                            name: row.name.clone(),
                            scope: row.scope.clone(),
                            label: row.label.clone(),
                            detail: row.detail.clone(),
                            configured: row.configured,
                            saved: row.saved,
                            environment: row.environment,
                        };
                        card = card.child(
                            button(("remove-provider-key", index), "Remove key")
                                .danger()
                                .disabled(self.busy)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.confirm_remove(target.clone(), cx)
                                })),
                        );
                    }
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
