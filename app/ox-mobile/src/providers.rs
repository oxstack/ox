//! The host's provider registry on the phone.
//!
//! This screen reads the same allowlisted `ReadRows` snapshot as OX Desktop and
//! the web settings page. It shows only safe, projected values and adds one
//! custom endpoint with one static model through the signed typed `Edit`
//! request, and edits a provider's visible display name, endpoint, output limit
//! and the adapter options for its stored protocol. The host uses its saved
//! configuration for explicit connection tests and validates changes. API key
//! values stay on the host.
use crate::provider_setup::ProviderPreset;
use crate::{
    arcade::{self, Palette, Tone},
    keyboard_on_tap,
    mobile::keyboard_for,
    provider_setup::{
        self, InputTypes, ModelInputTypes, ModelView, NewProvider, ProviderView, StaticModelDraft,
        WIRE_CHOICES,
    },
};
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _,
    button::{Button, ButtonVariants as _},
    input::{Input, InputState},
    switch::Switch,
};
use gpui_mobile::KeyboardType;
use ox_desk_core::{
    reasoning_levels::REASONING_LEVELS,
    settings_protocol::{
        self as protocol,
        model::{Legacy, Outcome, ProbeResult, Snapshot},
    },
};
use ox_host_web::client::{self, PairedClient};
use std::collections::{BTreeMap, BTreeSet};
use std::io;

mod catalog;
mod edit;
mod legacy;
mod removal;

pub(crate) struct Providers {
    client: PairedClient,
    rows: Vec<ProviderView>,
    presets: Vec<ProviderPreset>,
    model_editor: Option<ModelEditor>,
    provider_editor: Option<edit::Editor>,
    legacy: Option<(Legacy, String)>,
    legacy_editor: Option<legacy::Editor>,
    revision: String,
    registry_readable: bool,
    /// True after the first successful snapshot. The add form stays hidden
    /// until then, so a save always runs against a known revision and list.
    loaded: bool,
    message: Option<Message>,
    busy: bool,
    request: Option<Task<()>>,
    id: Entity<InputState>,
    name: Entity<InputState>,
    base_url: Entity<InputState>,
    env_key: Entity<InputState>,
    discovery: bool,
    models_url: Entity<InputState>,
    model_id: Entity<InputState>,
    model_name: Entity<InputState>,
    context_window: Entity<InputState>,
    wire: Option<&'static str>,
    connection_test: Option<ConnectionTest>,
    catalog_endpoints: BTreeMap<String, String>,
    catalog: Option<Entity<catalog::Screen>>,
    /// Key variables the host has a value for. The values stay there.
    keys_set: BTreeSet<String>,
    _subscriptions: Vec<Subscription>,
}

/// The person wants to enter the key held by this environment variable.
pub(crate) struct AddKey(pub(crate) String);

impl EventEmitter<AddKey> for Providers {}

/// Which entry the model form opens: one the host saved, or a new one that may
/// start from an ID the provider reported.
#[derive(Clone, Copy)]
enum ModelEntry<'a> {
    Saved(&'a str),
    New(&'a str),
}

enum ModelTarget {
    Existing(ModelView),
    New(Entity<InputState>),
}

struct ModelEditor {
    provider: String,
    target: ModelTarget,
    revision: String,
    name: Entity<InputState>,
    alias: Option<Entity<InputState>>,
    context: Entity<InputState>,
    input_types: Option<InputTypes>,
    reasoning: Option<Entity<InputState>>,
    clear_reasoning: bool,
    default_reasoning_effort: Option<String>,
    reasoning_mandatory: Option<Option<bool>>,
    _subscriptions: Vec<Subscription>,
}

enum SaveKind {
    /// Carries the new provider's key variable.
    Add(Option<String>),
    ProviderEdit,
    Model,
    Legacy,
    RemoveProvider,
}

struct Message {
    success: bool,
    text: SharedString,
    /// The key variable of a provider that was just added.
    key: Option<String>,
}

impl Message {
    fn success(text: impl Into<SharedString>) -> Self {
        Self {
            success: true,
            text: text.into(),
            key: None,
        }
    }

    fn error(text: impl Into<SharedString>) -> Self {
        Self {
            success: false,
            text: text.into(),
            key: None,
        }
    }
}

impl Providers {
    pub(crate) fn new(client: PairedClient, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let id = cx.new(|cx| InputState::new(window, cx).placeholder("e.g. local_gateway"));
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Shown in OX"));
        let base_url =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://models.example.test/v1"));
        let env_key = cx.new(|cx| InputState::new(window, cx).placeholder("PROVIDER_API_KEY"));
        let models_url = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Optional, defaults to provider's /models")
        });
        let model_id = cx.new(|cx| InputState::new(window, cx).placeholder("upstream model ID"));
        let model_name =
            cx.new(|cx| InputState::new(window, cx).placeholder("Optional display name"));
        let context_window =
            cx.new(|cx| InputState::new(window, cx).placeholder("Optional, e.g. 131072"));
        let subscriptions = [
            (&id, KeyboardType::Default),
            (&name, KeyboardType::Default),
            (&base_url, KeyboardType::URL),
            (&env_key, KeyboardType::Default),
            (&models_url, KeyboardType::URL),
            (&model_id, KeyboardType::Default),
            (&model_name, KeyboardType::Default),
            (&context_window, KeyboardType::NumberPad),
        ]
        .into_iter()
        .map(|(field, kind)| {
            cx.subscribe_in(field, window, move |_, _, event, window, cx| {
                keyboard_for(kind, event, window, cx);
                cx.notify();
            })
        })
        .collect();
        let mut view = Self {
            client,
            rows: Vec::new(),
            presets: Vec::new(),
            model_editor: None,
            provider_editor: None,
            legacy: None,
            legacy_editor: None,
            revision: String::new(),
            registry_readable: true,
            loaded: false,
            message: None,
            busy: false,
            request: None,
            id,
            name,
            base_url,
            env_key,
            discovery: false,
            models_url,
            model_id,
            model_name,
            context_window,
            wire: None,
            connection_test: None,
            catalog_endpoints: BTreeMap::new(),
            catalog: None,
            keys_set: BTreeSet::new(),
            _subscriptions: subscriptions,
        };
        view.load(window, cx);
        view
    }

    /// Read what the host reports. Everything typed here stays.
    pub(crate) fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.catalog = None;
        self.catalog_endpoints.clear();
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
                        this.revision.clone_from(&snapshot.revisions.registry);
                        this.presets = provider_setup::presets(&snapshot);
                        this.registry_readable = snapshot.registry.is_some();
                        this.rows = provider_setup::providers(&snapshot);
                        this.catalog_endpoints = snapshot.provider_catalog_endpoints;
                        this.keys_set = snapshot
                            .credentials
                            .into_iter()
                            .filter(|key| key.configured && (key.saved || key.environment))
                            .map(|key| key.name)
                            .collect();
                        // The new provider has the key this message asked for.
                        this.message.take_if(|message| {
                            message
                                .key
                                .as_ref()
                                .is_some_and(|key| this.keys_set.contains(key))
                        });
                        if !snapshot.lossless_input_modalities
                            && let Some(editor) = &mut this.model_editor
                        {
                            editor.input_types = None;
                        }
                        this.legacy = snapshot
                            .legacy
                            .map(|value| (value, snapshot.revisions.legacy));
                        this.loaded = true;
                        if !snapshot.issues.is_empty() {
                            this.message = Some(Message::error(snapshot.issues.join(" ")));
                        }
                        this.discard_stale_provider(window, cx);
                    }
                    Err(error) => this.message = Some(Message::error(error.to_string())),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn draft(&self, cx: &Context<Self>) -> NewProvider {
        NewProvider {
            id: self.id.read(cx).value().to_string(),
            name: self.name.read(cx).value().to_string(),
            base_url: self.base_url.read(cx).value().to_string(),
            wire_api: self.wire.unwrap_or_default().to_owned(),
            env_key: self.env_key.read(cx).value().to_string(),
            discovery: self.discovery,
            models_url: self.models_url.read(cx).value().to_string(),
            model_id: self.model_id.read(cx).value().to_string(),
            model_name: self.model_name.read(cx).value().to_string(),
            context_window: self.context_window.read(cx).value().to_string(),
        }
    }

    fn prefill(&mut self, preset: &ProviderPreset, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_use_presets() || !self.presets.contains(preset) || !self.draft(cx).is_empty() {
            return;
        }
        let draft = &preset.draft;
        let Some(wire) = WIRE_CHOICES
            .into_iter()
            .find(|wire| *wire == draft.wire_api)
        else {
            return;
        };
        self.wire = Some(wire);
        self.discovery = draft.discovery;
        for (field, value) in [
            (&self.id, &draft.id),
            (&self.name, &draft.name),
            (&self.base_url, &draft.base_url),
            (&self.env_key, &draft.env_key),
            (&self.models_url, &draft.models_url),
            (&self.model_id, &draft.model_id),
        ] {
            field.update(cx, |input, cx| input.set_value(value.clone(), window, cx));
        }
        self.message = None;
        cx.notify();
    }

    fn can_use_presets(&self) -> bool {
        !self.busy
            && self.registry_readable
            && self.model_editor.is_none()
            && self.legacy_editor.is_none()
            && !self.presets.is_empty()
    }

    fn clear_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.draft(cx).is_empty() {
            return;
        }
        self.clear_form(window, cx);
        self.message = None;
        window.blur(cx);
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let add = self.draft(cx);
        let request = match provider_setup::add_provider(&self.revision, &self.rows, &add) {
            Ok(request) => request,
            Err(message) => {
                self.message = Some(Message::error(message));
                cx.notify();
                return;
            }
        };
        let notice = format!("Added provider {} on the host.", add.id.trim());
        let key = add.env_key.trim();
        let key = (!key.is_empty()).then(|| key.to_owned());
        self.save_request(request, notice, SaveKind::Add(key), window, cx);
    }

    fn begin_model(
        &mut self,
        provider: &str,
        revision: &str,
        entry: ModelEntry<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy
            || self.provider_editor.is_some()
            || self.model_editor.is_some()
            || self.legacy_editor.is_some()
            || !self.registry_readable
            || revision.is_empty()
            || self.revision != revision
        {
            return;
        }
        let Some(row) = self.rows.iter().find(|row| row.id == provider) else {
            return;
        };
        let target = match entry {
            ModelEntry::Saved(id) => {
                let Some(model) = row
                    .models
                    .iter()
                    .find(|model| model.id.as_deref() == Some(id))
                else {
                    return;
                };
                ModelTarget::Existing(model.clone())
            }
            ModelEntry::New(id) => ModelTarget::New(cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Upstream model ID")
                    .default_value(id.to_owned())
            })),
        };
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Model display name"));
        let context = cx.new(|cx| InputState::new(window, cx).placeholder("e.g. 131072"));
        if let ModelTarget::Existing(original) = &target {
            name.update(cx, |input, cx| {
                input.set_value(original.name.as_deref().unwrap_or_default(), window, cx);
            });
            let tokens = original
                .context_window
                .map(|value| value.to_string())
                .unwrap_or_default();
            context.update(cx, |input, cx| input.set_value(tokens, window, cx));
        }
        let (id_input, alias) = match &target {
            ModelTarget::Existing(model) => (
                None,
                model.alias.editable_value().map(|alias| {
                    cx.new(|cx| InputState::new(window, cx).default_value(alias.to_owned()))
                }),
            ),
            ModelTarget::New(input) => (Some(input), None),
        };
        let input_types = match &target {
            ModelTarget::Existing(model) => model.input_types.choice(),
            ModelTarget::New(_) => row
                .lossless_input_modalities
                .then_some(InputTypes::ProviderDefault),
        };
        let reasoning = match &target {
            ModelTarget::Existing(model) => model.reasoning_levels.editable().map(|(levels, _)| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("low, medium, high")
                        .default_value(levels.join(", "))
                })
            }),
            ModelTarget::New(_) => None,
        };
        let default_reasoning_effort = match &target {
            ModelTarget::Existing(model) => model
                .default_reasoning_effort
                .editable()
                .map(|value| value.unwrap_or_default().to_owned()),
            ModelTarget::New(_) => None,
        };
        let reasoning_mandatory = match &target {
            ModelTarget::Existing(model) => model.reasoning_mandatory.editable(),
            ModelTarget::New(_) => None,
        };
        let subscriptions = [&name]
            .into_iter()
            .chain(id_input)
            .chain(alias.as_ref())
            .chain(reasoning.as_ref())
            .map(|input| (input, KeyboardType::Default))
            .chain([(&context, KeyboardType::NumberPad)])
            .map(|(input, kind)| {
                cx.subscribe_in(input, window, move |_, _, event, window, cx| {
                    keyboard_for(kind, event, window, cx);
                    cx.notify();
                })
            })
            .collect();
        self.model_editor = Some(ModelEditor {
            provider: provider.to_owned(),
            target,
            revision: revision.to_owned(),
            name,
            alias,
            context,
            input_types,
            reasoning,
            clear_reasoning: false,
            default_reasoning_effort,
            reasoning_mandatory,
            _subscriptions: subscriptions,
        });
        self.message = None;
        window.blur(cx);
        cx.notify();
    }

    /// Whether a form or catalog covers the provider list, so Back closes that
    /// first. An edit already on its way to the host still owns its form.
    pub(crate) fn has_form(&self) -> bool {
        self.catalog.is_some()
            || (!self.busy
                && (self.model_editor.is_some()
                    || self.provider_editor.is_some()
                    || self.legacy_editor.is_some()))
    }

    /// Close the nearest form or catalog that covers the provider list.
    pub(crate) fn close_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_form() {
            return;
        }
        // The catalog lies over an open form, so it goes first and alone.
        let _closed = self.catalog.take().is_some()
            || self.model_editor.take().is_some()
            || self.provider_editor.take().is_some()
            || self.legacy_editor.take().is_some();
        self.message = None;
        window.blur(cx);
        cx.notify();
    }

    /// Open the form for a model the provider reported: the entry the host
    /// already saved for it, or a new one with its ID filled in.
    fn open_reported_model(
        &mut self,
        provider: &str,
        revision: &str,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.catalog = None;
        let saved = self.has_static_model(provider, id);
        let entry = if saved {
            ModelEntry::Saved(id)
        } else {
            ModelEntry::New(id)
        };
        self.begin_model(provider, revision, entry, window, cx);
        if self.model_editor.is_none() {
            self.message = Some(Message::error(
                "The provider list changed. Refresh it, then open the catalog again.",
            ));
        }
        cx.notify();
    }

    fn has_static_model(&self, provider: &str, id: &str) -> bool {
        self.rows
            .iter()
            .filter(|row| row.id == provider)
            .flat_map(|row| &row.models)
            .any(|model| model.id.as_deref() == Some(id))
    }

    fn save_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.model_editor.as_ref().filter(|_| !self.busy) else {
            return;
        };
        if self.revision != editor.revision || !self.registry_readable {
            self.message = Some(Message::error(
                "The provider list changed. Refresh it before saving a model.",
            ));
            cx.notify();
            return;
        }
        let name = editor.name.read(cx).value();
        let context = editor.context.read(cx).value();
        let alias = editor.alias.as_ref().map(|input| input.read(cx).value());
        let reasoning = editor
            .reasoning
            .as_ref()
            .map(|input| input.read(cx).value().to_string());
        let (request, notice) = match &editor.target {
            ModelTarget::Existing(original) => (
                provider_setup::edit_static_model(
                    &editor.revision,
                    &editor.provider,
                    original,
                    StaticModelDraft {
                        name: name.as_ref(),
                        context: context.as_ref(),
                        input_types: editor.input_types,
                        alias: alias.as_deref(),
                        reasoning: reasoning.as_deref(),
                        clear_reasoning: editor.clear_reasoning,
                        default_reasoning_effort: editor.default_reasoning_effort.as_deref(),
                        reasoning_mandatory: editor.reasoning_mandatory,
                    },
                ),
                format!(
                    "Updated {} on the host.",
                    original.id.as_deref().unwrap_or_default()
                ),
            ),
            ModelTarget::New(input) => {
                let id = input.read(cx).value();
                (
                    provider_setup::add_static_model(
                        &editor.revision,
                        &self.rows,
                        &editor.provider,
                        id.as_ref(),
                        name.as_ref(),
                        context.as_ref(),
                        editor.input_types,
                    ),
                    format!("Added {} to {}.", id.trim(), editor.provider),
                )
            }
        };
        let request = match request {
            Ok(request) => request,
            Err(error) => {
                self.message = Some(Message::error(error));
                cx.notify();
                return;
            }
        };
        self.save_request(request, notice, SaveKind::Model, window, cx);
    }

    fn model_removal_request(&self, editor: &ModelEditor) -> Option<protocol::Request> {
        let ModelTarget::Existing(model) = &editor.target else {
            return None;
        };
        if !self.registry_readable {
            return None;
        }
        provider_setup::remove_static_model(
            &editor.revision,
            &self.revision,
            &self.rows,
            &editor.provider,
            model,
        )
    }

    fn remove_model(
        &mut self,
        revision: &str,
        provider: &str,
        model: &ModelView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.model_editor.as_ref().filter(|editor| {
            !self.busy
                && editor.revision == revision
                && editor.provider == provider
                && matches!(&editor.target, ModelTarget::Existing(current) if current == model)
        }) else {
            return;
        };
        let Some(request) = self.model_removal_request(editor) else {
            return;
        };
        let notice = format!("Removed the saved static entry for {}.", model_label(model));
        self.save_request(request, notice, SaveKind::Model, window, cx);
    }

    fn save_request(
        &mut self,
        request: protocol::Request,
        notice: String,
        kind: SaveKind,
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
                        this.message = Some(Message::success(notice));
                        match kind {
                            SaveKind::Add(key) => {
                                if let Some(message) = &mut this.message {
                                    message.key = key;
                                }
                                this.clear_form(window, cx);
                            }
                            SaveKind::ProviderEdit => {
                                window.blur(cx);
                                this.provider_editor = None;
                            }
                            SaveKind::Model => {
                                window.blur(cx);
                                this.model_editor = None;
                            }
                            SaveKind::Legacy => {
                                window.blur(cx);
                                this.legacy_editor = None;
                            }
                            SaveKind::RemoveProvider => {}
                        }
                        this.load(window, cx);
                    }
                    Ok(Outcome::ChangedOnDisk { .. }) => {
                        match kind {
                            SaveKind::ProviderEdit => this.provider_editor = None,
                            SaveKind::Model => this.model_editor = None,
                            SaveKind::Add(_) | SaveKind::Legacy | SaveKind::RemoveProvider => {}
                        }
                        if matches!(kind, SaveKind::ProviderEdit | SaveKind::Model | SaveKind::RemoveProvider) {
                            this.loaded = false;
                            this.registry_readable = false;
                            window.blur(cx);
                        }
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

    fn test_saved_connection(
        &mut self,
        id: &str,
        revision: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy
            || !self.registry_readable
            || self.model_editor.is_some()
            || self.provider_editor.is_some()
        {
            return;
        }
        let Some(request) =
            provider_setup::probe_saved_provider(id, revision, &self.revision, &self.rows)
        else {
            return;
        };
        let fallback_request =
            provider_setup::test_saved_provider(id, revision, &self.revision, &self.rows);
        let discovery_on = self
            .rows
            .iter()
            .find(|row| row.id == id)
            .is_none_or(ProviderView::discovery_enabled);

        let id = id.to_owned();
        let revision = revision.to_owned();
        let is_probe = matches!(request, protocol::Request::ProbeProvider { .. });
        self.connection_test = Some(ConnectionTest {
            id: id.clone(),
            revision: revision.clone(),
            result: None,
        });
        self.busy = true;
        self.message = None;
        window.blur(cx);
        let client = self.client.clone();
        let task = cx.background_spawn(async move {
            let runtime = client::runtime()?;
            if is_probe {
                let body = serde_json::to_value(&request).map_err(io::Error::other)?;
                match runtime.block_on(client.settings(body)) {
                    Ok(reply) => {
                        let probe = serde_json::from_value::<ProbeResult>(reply).map_err(|_| {
                            io::Error::other(
                                "The host returned an unsupported provider probe response.",
                            )
                        })?;
                        return Ok(provider_setup::summarize_probe(probe, discovery_on));
                    }
                    Err(error)
                        if provider_setup::is_unsupported_probe_error(&error.to_string()) =>
                    {
                        if let Some(fallback) = fallback_request {
                            let body = serde_json::to_value(fallback).map_err(io::Error::other)?;
                            let reply = runtime.block_on(client.settings(body))?;
                            let count = serde_json::from_value::<usize>(reply).map_err(|_| {
                                io::Error::other(
                                    "The host returned an unsupported provider test response.",
                                )
                            })?;
                            let unit = if count == 1 { "model" } else { "models" };
                            return Ok(provider_setup::ProbeSummary::Matched {
                                message: format!("Connection verified. Discovered {count} {unit}."),
                            });
                        }
                        return Err(error);
                    }
                    Err(error) => return Err(error),
                }
            }
            let body = serde_json::to_value(request).map_err(io::Error::other)?;
            let reply = runtime.block_on(client.settings(body))?;
            let count = serde_json::from_value::<usize>(reply).map_err(|_| {
                io::Error::other("The host returned an unsupported provider test response.")
            })?;
            let unit = if count == 1 { "model" } else { "models" };
            Ok(provider_setup::ProbeSummary::Matched {
                message: format!("Connection verified. Discovered {count} {unit}."),
            })
        });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, _, cx| {
                this.busy = false;
                if let Some(test) = this
                    .connection_test
                    .as_mut()
                    .filter(|test| test.id == id && test.revision == revision)
                {
                    test.result = Some(match result {
                        Ok(provider_setup::ProbeSummary::Matched { message }) => {
                            ConnectionOutcome {
                                message: Message::success(message),
                                detected: None,
                            }
                        }
                        Ok(provider_setup::ProbeSummary::Detected { message, probe }) => {
                            ConnectionOutcome {
                                message: Message::success(message),
                                detected: Some(probe),
                            }
                        }
                        Err(error) => ConnectionOutcome {
                            message: Message::error(error.to_string()),
                            detected: None,
                        },
                    });
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn apply_detected_endpoint(
        &mut self,
        id: &str,
        revision: &str,
        probe: ProbeResult,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || !self.registry_readable {
            return;
        }
        let Some(request) =
            provider_setup::apply_probe_fix(id, revision, &self.revision, &self.rows, &probe)
        else {
            return;
        };
        let notice = format!(
            "Updated {} to {} ({}).",
            id,
            probe.base_url,
            wire_label(&probe.wire_api)
        );
        self.connection_test = None;
        self.save_request(request, notice, SaveKind::ProviderEdit, window, cx);
    }

    fn testing_connection(&self) -> bool {
        self.connection_test
            .as_ref()
            .is_some_and(|test| test.result.is_none())
    }

    fn clear_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wire = None;
        self.discovery = false;
        for field in [
            &self.id,
            &self.name,
            &self.base_url,
            &self.env_key,
            &self.models_url,
            &self.model_id,
            &self.model_name,
            &self.context_window,
        ] {
            field.update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    fn edit_model_form(&self, editor: &ModelEditor, cx: &mut Context<Self>) -> gpui::Div {
        let palette = Palette::get(cx);
        let (title, id_input) = match &editor.target {
            ModelTarget::Existing(_) => ("EDIT MODEL".to_owned(), None),
            ModelTarget::New(input) => (
                format!("ADD MODEL TO {}", editor.provider.to_uppercase()),
                Some(input),
            ),
        };
        let stale = self.revision != editor.revision;
        let fields_disabled = self.busy || stale;
        let removable = match &editor.target {
            ModelTarget::Existing(model) if self.model_removal_request(editor).is_some() => {
                Some(model.clone())
            }
            _ => None,
        };
        arcade::card(palette)
            .child(arcade::section_rule(palette, title, cx))
            .when(id_input.is_none(), |form| {
                form.child(hint(format!("Provider: {}", editor.provider), cx))
            })
            .when(stale, |form| {
                form.child(hint(
                    "The provider list changed. Return to it before saving a model.",
                    cx,
                ))
            })
            .when_some(id_input, |form, input| {
                form.child(field(
                    "Upstream model ID (required)",
                    input,
                    fields_disabled,
                    cx,
                ))
            })
            .child(field("Display name", &editor.name, fields_disabled, cx))
            .when(id_input.is_none(), |form| match &editor.alias {
                Some(alias) => form
                    .child(field("Model alias (optional)", alias, fields_disabled, cx))
                    .child(hint(
                        "Leave blank for the default alias. Enter keys in Provider API keys.",
                        cx,
                    ))
                    .when(
                        matches!(&editor.target, ModelTarget::Existing(model)
                            if model.alias.editable_value().is_some_and(|alias| !alias.is_empty())),
                        |form| {
                            form.child(hint(
                                "Favorites and existing sessions keep the alias they saved.",
                                cx,
                            ))
                        },
                    ),
                None => form.child(hint("The model alias is managed on the host.", cx)),
            })
            .child(field(
                "Context window (optional)",
                &editor.context,
                fields_disabled,
                cx,
            ))
            .child(self.model_input_types(editor, fields_disabled, cx))
            .when(id_input.is_none(), |form| {
                form.child(self.model_reasoning_levels(editor, fields_disabled, cx))
            })
            .child(
                button(
                    "cancel-static-model",
                    if stale { "Back to providers" } else { "Cancel" },
                )
                .w_full()
                .disabled(self.busy)
                .on_click(cx.listener(|this, _, window, cx| {
                    window.blur(cx);
                    this.model_editor = None;
                    this.message = None;
                    cx.notify();
                })),
            )
            .when_some(removable, |form, model| {
                let revision = editor.revision.clone();
                let provider = editor.provider.clone();
                let label = format!("Remove {} from {}", model_label(&model), provider);
                form.child(
                    button("remove-static-model", "Remove model")
                        .danger()
                        .accessibility_label(label)
                        .disabled(fields_disabled)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.remove_model(&revision, &provider, &model, window, cx);
                        })),
                )
            })
    }

    fn model_input_types(
        &self,
        editor: &ModelEditor,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let field = column().child(arcade::section_rule(Palette::get(cx), "INPUT TYPES", cx));
        let Some(selected) = editor.input_types else {
            let message = match &editor.target {
                ModelTarget::Existing(model) if model.input_types == ModelInputTypes::Private => {
                    "Input types stay private on the host."
                }
                ModelTarget::Existing(model) if model.input_types == ModelInputTypes::Custom => {
                    "Custom input types are configured on the host."
                }
                _ => "Update OX on the host to edit input types.",
            };
            return field.child(hint(message, cx));
        };

        let editor_id = editor.name.entity_id();
        field.children(
            [
                (InputTypes::ProviderDefault, "Provider default"),
                (InputTypes::TextOnly, "Text only"),
                (InputTypes::TextAndImages, "Text and images"),
            ]
            .into_iter()
            .enumerate()
            .map(|(index, (choice, label))| {
                button(("model-input-types", index), label)
                    .selected(choice == selected)
                    .disabled(disabled)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.busy
                            && this.registry_readable
                            && let Some(editor) = this.model_editor.as_mut()
                            && editor.name.entity_id() == editor_id
                            && editor.revision == this.revision
                            && editor.input_types.is_some()
                        {
                            editor.input_types = Some(choice);
                            cx.notify();
                        }
                    }))
            }),
        )
    }

    fn model_reasoning_levels(
        &self,
        editor: &ModelEditor,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let palette = Palette::get(cx);
        let section = column().child(arcade::section_rule(palette, "REASONING LEVELS", cx));
        let (explicit, message) = match &editor.target {
            ModelTarget::Existing(model) => match &model.reasoning_levels {
                provider_setup::ModelReasoningLevels::Editable { explicit, .. } => {
                    (*explicit, None)
                }
                provider_setup::ModelReasoningLevels::OlderHost => (
                    false,
                    Some("Update OX on the host to edit reasoning levels."),
                ),
                provider_setup::ModelReasoningLevels::Private => {
                    (false, Some("Reasoning levels stay private on the host."))
                }
                provider_setup::ModelReasoningLevels::Custom => {
                    (false, Some("Reasoning levels are configured on the host."))
                }
            },
            ModelTarget::New(_) => (
                false,
                Some("Save the model before setting its reasoning levels."),
            ),
        };
        let editor_id = editor.name.entity_id();
        let section = match editor.reasoning.as_ref() {
            Some(input) => section
                .child(field("Reasoning levels", input, disabled, cx))
                .child(hint(
                    "Comma-separated in the order OX should offer them: none, minimal, low, medium, high, xhigh, max. Leave blank for the provider default.",
                    cx,
                ))
                .when(explicit, |form| {
                    form.child(
                        button("use-provider-reasoning-default", "Use provider default")
                            .w_full()
                            .disabled(disabled)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if this.busy || !this.registry_readable {
                                    return;
                                }
                                if let Some(editor) = this.model_editor.as_mut()
                                    && editor.name.entity_id() == editor_id
                                    && editor.revision == this.revision
                                {
                                    let input = editor.reasoning.clone();
                                    editor.clear_reasoning = true;
                                    if let Some(input) = input {
                                        input.update(cx, |input, cx| {
                                            input.set_value("", window, cx);
                                        });
                                    }
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    cx.notify();
                                }
                            })),
                    )
                }),
            None => section.child(hint(
                message.unwrap_or("Reasoning levels are configured on the host."),
                cx,
            )),
        };
        section
            .when_some(
                editor.default_reasoning_effort.as_deref(),
                |form, selected| {
                    let choices = std::iter::once(("", "Provider default"))
                        .chain(REASONING_LEVELS.iter().copied().map(|level| (level, level)));
                    form.child(arcade::eyebrow(
                        palette,
                        Tone::Muted,
                        "DEFAULT REASONING EFFORT",
                        cx,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .children(choices.enumerate().map(|(index, (value, caption))| {
                                let value_owned = value.to_owned();
                                button(("model-default-reasoning", index), caption)
                                    .selected(selected == value)
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if !this.busy
                                            && this.registry_readable
                                            && let Some(editor) = this.model_editor.as_mut()
                                            && editor.name.entity_id() == editor_id
                                            && editor.revision == this.revision
                                        {
                                            arcade::haptics::trigger(
                                                arcade::haptics::Haptic::Light,
                                            );
                                            editor.default_reasoning_effort =
                                                Some(value_owned.clone());
                                            cx.notify();
                                        }
                                    }))
                            })),
                    )
                },
            )
            .when_some(editor.reasoning_mandatory, |form, selected| {
                form.child(arcade::eyebrow(
                    palette,
                    Tone::Muted,
                    "REASONING IS MANDATORY",
                    cx,
                ))
                .child(
                    div().flex().flex_wrap().gap_2().children(
                        [
                            (None, "Provider default"),
                            (Some(false), "Off"),
                            (Some(true), "On"),
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(index, (choice, caption))| {
                            button(("model-reasoning-mandatory", index), caption)
                                .selected(selected == choice)
                                .disabled(disabled)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.busy
                                        && this.registry_readable
                                        && let Some(editor) = this.model_editor.as_mut()
                                        && editor.name.entity_id() == editor_id
                                        && editor.revision == this.revision
                                    {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        editor.reasoning_mandatory = Some(choice);
                                        cx.notify();
                                    }
                                }))
                        }),
                    ),
                )
            })
    }

    fn form(&self, busy: bool, cx: &mut Context<Self>) -> gpui::Div {
        let palette = Palette::get(cx);
        let has_presets = !self.presets.is_empty();
        let draft_empty = self.draft(cx).is_empty();
        let mut protocols = div().flex().flex_wrap().gap_2();
        for (index, wire) in WIRE_CHOICES.into_iter().enumerate() {
            let selected = self.wire.unwrap_or("responses") == wire;
            protocols = protocols.child(
                button(("provider-wire", index), wire_label(wire))
                    .selected(selected)
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        this.wire = Some(wire);
                        cx.notify();
                    })),
            );
        }
        arcade::card(palette)
            .child(arcade::section_rule(
                palette,
                "ADD PROVIDER & STATIC MODEL",
                cx,
            ))
            .when(has_presets, |form| {
                form.child(
                    column()
                        .child(arcade::eyebrow(palette, Tone::Muted, "PRESETS", cx))
                        .child(div().flex().flex_wrap().gap_2().children(
                            self.presets.iter().cloned().enumerate().map(|(index, preset)| {
                                button(
                                    ("provider-preset", index),
                                    format!("Prefill {}", preset.label),
                                )
                                .disabled(busy || !draft_empty)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    this.prefill(&preset, window, cx);
                                }))
                            }),
                        )),
                )
            })
            .child(field("Provider ID (required)", &self.id, busy, cx))
            .child(field("Display name", &self.name, busy, cx))
            .child(field("API endpoint (required)", &self.base_url, busy, cx))
            .child(hint(
                "HTTPS, or HTTP on a loopback host such as 127.0.0.1 or localhost.",
                cx,
            ))
            .child(arcade::eyebrow(palette, Tone::Muted, "PROTOCOL", cx))
            .child(protocols)
            .child(field(
                "Key environment variable (optional)",
                &self.env_key,
                busy,
                cx,
            ))
            .child(hint(
                "Enter a variable name such as OPENROUTER_API_KEY. The key value stays on the host and is never sent from this screen.",
                cx,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .min_h(px(arcade::TOUCH_TARGET))
                    .child(
                        Switch::new("add-provider-discovery")
                            .label("Discover models automatically")
                            .checked(self.discovery)
                            .disabled(busy)
                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                this.discovery = *on;
                                cx.notify();
                            })),
                    ),
            )
            .child(field(
                "Model catalog URL (optional)",
                &self.models_url,
                busy,
                cx,
            ))
            .child(arcade::section_rule(
                palette,
                if self.discovery {
                    "STATIC MODEL (OPTIONAL)"
                } else {
                    "STATIC MODEL"
                },
                cx,
            ))
            .child(field(
                if self.discovery {
                    "Upstream model ID (optional)"
                } else {
                    "Upstream model ID (required)"
                },
                &self.model_id,
                busy,
                cx,
            ))
            .child(field("Model display name", &self.model_name, busy, cx))
            .child(field(
                "Context window (optional)",
                &self.context_window,
                busy,
                cx,
            ))
            .when(!draft_empty, |form| {
                form.child(
                    button("clear-provider-form", "Clear form")
                        .w_full()
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            this.clear_draft(window, cx);
                        })),
                )
            })
            .child(hint(
                if self.discovery {
                    "The host validates this edit and discovers models from the endpoint."
                } else {
                    "The host validates this edit. Model discovery stays off, so OX uses only the static model above."
                },
                cx,
            ))
    }
}

impl Providers {
    /// The Save of the form on screen. The list has one only while the form
    /// for a new provider holds something.
    fn save_button(&self, cx: &mut Context<Self>) -> Option<Button> {
        if !self.loaded || self.catalog.is_some() {
            return None;
        }
        let saving = self.busy && !self.testing_connection();
        if let Some(editor) = &self.legacy_editor {
            return Some(self.save_legacy_button(editor, cx));
        }
        if let Some(editor) = &self.provider_editor {
            return Some(self.save_provider_button(editor, cx));
        }
        if !self.registry_readable {
            return None;
        }
        if let Some(editor) = &self.model_editor {
            return Some(
                button(
                    "save-static-model",
                    if saving {
                        "Saving…"
                    } else {
                        "Save model settings"
                    },
                )
                .disabled(self.busy || self.revision != editor.revision)
                .on_click(cx.listener(|this, _, window, cx| this.save_model(window, cx))),
            );
        }
        let draft = self.draft(cx);
        if draft.is_empty() {
            return None;
        }
        let complete = !draft.id.trim().is_empty()
            && !draft.base_url.trim().is_empty()
            && (draft.discovery || !draft.model_id.trim().is_empty());
        Some(
            button(
                "save-provider",
                if saving {
                    "Saving…"
                } else {
                    "Save provider on this host"
                },
            )
            .disabled(self.busy || !complete)
            .on_click(cx.listener(|this, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                this.save(window, cx);
            })),
        )
    }

    /// What the host answered, next to the button that asked it. The forms are
    /// longer than the screen, so both stay outside the part that scrolls.
    fn footer(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let palette = Palette::get(cx);
        let save = self.save_button(cx);
        let error = self
            .provider_editor
            .as_ref()
            .and_then(|editor| self.provider_edit(editor, cx).err());
        if self.message.is_none() && save.is_none() {
            return None;
        }
        Some(
            column()
                .pt_2()
                .when_some(self.message.as_ref(), |footer, message| {
                    let (tone, heading) = if message.success {
                        (Tone::Success, "UPDATED")
                    } else {
                        (Tone::Error, "PROVIDER ERROR")
                    };
                    footer
                        .child(arcade::banner_dismiss(
                            palette,
                            tone,
                            heading,
                            message.text.clone(),
                            "dismiss-providers-message",
                            cx.listener(|this, _, _, cx| {
                                this.message = None;
                                cx.notify();
                            }),
                            cx,
                        ))
                        .when_some(message.key.clone(), |footer, key| {
                            footer.child(
                                button("add-new-provider-key", "Add its API key")
                                    .w_full()
                                    .disabled(self.busy)
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        cx.emit(AddKey(key.clone()));
                                    })),
                            )
                        })
                })
                .when_some(error, |footer, error| footer.child(hint(error, cx)))
                .when_some(save, |footer, save| {
                    footer.child(arcade::primary_keycap(save, palette).w_full())
                }),
        )
    }
}

fn wire_label(wire: &str) -> &'static str {
    match wire {
        "responses" => "Responses",
        "chat_completions" => "Chat completions",
        "anthropic_messages" => "Anthropic messages",
        _ => "Other",
    }
}

impl Render for Providers {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(editor) = &self.provider_editor
            && let Some(field) = self.focused_provider_field(editor, window, cx)
        {
            return column()
                .flex_1()
                .min_h_0()
                .child(scroll("focused-provider-field").child(field));
        }
        let body = self.body(cx);
        column()
            .flex_1()
            .min_h_0()
            .child(body)
            .children(self.footer(cx))
    }
}

impl Providers {
    fn body(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        if let Some(catalog) = &self.catalog {
            return column()
                .id("provider-catalog")
                .flex_1()
                .min_h_0()
                .child(catalog.clone());
        }
        let palette = Palette::get(cx);
        let busy = self.busy;
        let editing_provider = self.provider_editor.is_some();
        let mut view = scroll(if editing_provider {
            "provider-edit"
        } else {
            "providers"
        });
        if !editing_provider {
            view = view.child(
                arcade::card(palette)
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child("API keys stay on the host. Connection tests use the provider settings saved there."),
                    )
                    .child(
                        button(
                            "refresh-providers",
                            if busy && !self.testing_connection() {
                                "Loading…"
                            } else {
                                "Refresh"
                            },
                        )
                        .w_full()
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            this.load(window, cx);
                        })),
                    ),
            );
        }
        if !self.loaded {
            if busy {
                view = view.child(arcade::banner(
                    palette,
                    Tone::Accent,
                    "LOADING",
                    "Reading providers from the host…",
                    cx,
                ));
            }
            return view;
        }
        if let Some(editor) = &self.legacy_editor {
            return view.child(self.legacy_form(editor, cx));
        }
        if let Some(editor) = &self.provider_editor {
            return view.child(self.provider_edit_form(editor, cx));
        }
        if self.legacy.is_some() && self.model_editor.is_none() {
            view = view.child(
                button("edit-legacy-codex", "Legacy Codex settings")
                    .w_full()
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        this.begin_edit_legacy(window, cx);
                    })),
            );
        }
        if !self.registry_readable {
            return view.child(arcade::banner(
                palette,
                Tone::Error,
                "REGISTRY UNREADABLE",
                "The host could not read its provider registry. Correct it on the host, then refresh.",
                cx,
            ));
        }
        if self.rows.is_empty() && !busy {
            view = view.child(arcade::banner(
                palette,
                Tone::Muted,
                "NO PROVIDERS",
                "No providers are configured on this host yet.",
                cx,
            ));
        }
        if let Some(editor) = &self.model_editor {
            return view.child(self.edit_model_form(editor, cx));
        }
        if !self.rows.is_empty() {
            view = view.child(arcade::section_rule(
                palette,
                format!("CONFIGURED · {}", self.rows.len()),
                cx,
            ));
        }
        for provider in &self.rows {
            view = view.child(card(provider, self, cx));
        }
        view.child(self.form(busy, cx))
    }
}

fn card(provider: &ProviderView, view: &Providers, cx: &mut Context<Providers>) -> gpui::Div {
    let palette = Palette::get(cx);
    let mono = cx.theme().mono_font_family.clone();
    let busy = view.busy;
    let test = view
        .connection_test
        .as_ref()
        .filter(|test| test.id == provider.id && test.revision == view.revision);
    let title = provider.name.clone().unwrap_or_else(|| provider.id.clone());
    let endpoint = provider
        .base_url
        .clone()
        .unwrap_or_else(|| "private value retained on the host".to_owned());
    let wire = provider.wire_api.as_deref().unwrap_or("responses");
    let key = provider
        .env_key
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let key_set = key.is_some_and(|name| view.keys_set.contains(name));
    let key_status = match key {
        Some(name) if key_set => format!("Key set on the host: {name}"),
        Some(name) => format!("No key on the host for {name}"),
        None => "No key variable set. Edit the provider to add one if it needs a key.".to_owned(),
    };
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
                        .child(title),
                )
                .child(arcade::status_pill(
                    palette,
                    Tone::Accent,
                    wire_label(wire).to_uppercase(),
                    cx,
                )),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(mono.clone())
                .text_xs()
                .text_color(rgb(palette.muted))
                .child(format!("{} · {endpoint}", provider.id)),
        )
        .child(hint(key_status, cx));
    if provider.models.is_empty() {
        card = card.child(hint("No static models listed", cx));
    } else {
        card = card.child(arcade::eyebrow(palette, Tone::Muted, "STATIC MODELS", cx));
        for (index, model) in provider.models.iter().enumerate() {
            let label = model_label(model);
            if let Some(id) = model.id.clone().filter(|id| !id.is_empty()) {
                let provider = provider.id.clone();
                let revision = view.revision.clone();
                card = card.child(
                    button(
                        SharedString::from(format!("edit-static-model-{provider}-{index}")),
                        format!("Edit {label}"),
                    )
                    .w_full()
                    .disabled(busy || revision.is_empty())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        this.begin_model(&provider, &revision, ModelEntry::Saved(&id), window, cx);
                    })),
                );
            } else {
                card = card.child(hint(label, cx));
            }
        }
    }
    if provider.has_private {
        card = card.child(hint("Some values stay private on the host.", cx));
    }
    let id = provider.id.clone();
    let revision = view.revision.clone();
    let add_id = id.clone();
    let add_revision = revision.clone();
    let mut actions = div().flex().flex_wrap().gap_2();
    if provider_setup::provider_edit::editable(provider) {
        let edit_id = provider.id.clone();
        let edit_revision = view.revision.clone();
        actions = actions.child(
            button(
                SharedString::from(format!("edit-provider-{edit_id}")),
                "Edit provider",
            )
            .accessibility_label(format!("Edit provider {edit_id}"))
            .disabled(busy || edit_revision.is_empty())
            .on_click(cx.listener(move |this, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                this.begin_edit_provider(
                    provider_setup::provider_edit::Target {
                        id: edit_id.clone(),
                        revision: edit_revision.clone(),
                    },
                    window,
                    cx,
                );
            })),
        );
    }
    if let Some(name) = key.map(str::to_owned) {
        actions = actions.child(
            button(
                SharedString::from(format!("provider-key-{}", provider.id)),
                if key_set {
                    "Replace API key"
                } else {
                    "Add API key"
                },
            )
            .disabled(busy)
            .on_click(cx.listener(move |_, _, _, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                cx.emit(AddKey(name.clone()));
            })),
        );
    }
    actions = actions
        .child(
            button(
                SharedString::from(format!("add-static-model-{add_id}")),
                "Add static model",
            )
            .accessibility_label(format!("Add static model to {add_id}"))
            .disabled(busy || add_revision.is_empty())
            .on_click(cx.listener(move |view, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                view.begin_model(&add_id, &add_revision, ModelEntry::New(""), window, cx);
            })),
        )
        .children(view.catalog_entry(provider, cx))
        .child(
            button(
                SharedString::from(format!("test-saved-provider-{id}")),
                if test.is_some_and(|test| test.result.is_none()) {
                    "Testing…"
                } else {
                    "Test connection"
                },
            )
            .accessibility_label(format!("Test saved connection for {id}"))
            .disabled(busy || revision.is_empty())
            .on_click(cx.listener(move |view, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                view.test_saved_connection(&id, &revision, window, cx);
            })),
        );
    card.child(actions)
        .when_some(
            test.and_then(|test| test.result.as_ref()),
            |card, outcome| {
                let dismiss_id =
                    SharedString::from(format!("dismiss-provider-test-{}", provider.id));
                let detected = outcome.detected.clone();
                let fix_id = provider.id.clone();
                let fix_revision = view.revision.clone();
                let (tone, heading) = if detected.is_some() {
                    (Tone::Warning, "ENDPOINT DETECTED")
                } else if outcome.message.success {
                    (Tone::Success, "CONNECTED")
                } else {
                    (Tone::Error, "TEST FAILED")
                };
                card.child(arcade::banner_dismiss(
                    palette,
                    tone,
                    heading,
                    outcome.message.text.clone(),
                    dismiss_id,
                    cx.listener(|this, _, _, cx| {
                        if this
                            .connection_test
                            .as_ref()
                            .is_some_and(|test| test.result.is_some())
                        {
                            this.connection_test = None;
                            cx.notify();
                        }
                    }),
                    cx,
                ))
                .when_some(detected, |card, probe| {
                    card.child(
                        button(
                            SharedString::from(format!("apply-probe-fix-{fix_id}")),
                            "Use detected endpoint",
                        )
                        .w_full()
                        .disabled(busy || fix_revision.is_empty())
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                                view.apply_detected_endpoint(
                                    &fix_id,
                                    &fix_revision,
                                    probe.clone(),
                                    window,
                                    cx,
                                );
                            },
                        )),
                    )
                })
            },
        )
        .child(view.remove_provider_action(provider, cx))
}

struct ConnectionOutcome {
    message: Message,
    detected: Option<ProbeResult>,
}

struct ConnectionTest {
    id: String,
    revision: String,
    result: Option<ConnectionOutcome>,
}

fn model_label(model: &ModelView) -> String {
    let mut label = match (&model.name, &model.id) {
        (Some(name), Some(id)) => format!("{name} ({id})"),
        (Some(name), None) => format!("{name} (private ID)"),
        (None, Some(id)) => id.clone(),
        (None, None) => "private model".to_owned(),
    };
    if let Some(window) = model.context_window {
        label.push_str(&format!(" · {window} tokens"));
    }
    label
}

fn field(
    label: &'static str,
    input: &Entity<InputState>,
    busy: bool,
    cx: &mut Context<Providers>,
) -> gpui::Div {
    let focus = input.read(cx).focus_handle(cx);
    let palette = Palette::get(cx);
    column()
        .child(div().text_sm().text_color(rgb(palette.muted)).child(label))
        .child(keyboard_on_tap(
            Input::new(input)
                .min_h(px(arcade::TOUCH_TARGET))
                .disabled(busy),
            focus,
        ))
}

fn hint(text: impl Into<SharedString>, cx: &Context<Providers>) -> gpui::Div {
    let palette = Palette::get(cx);
    div()
        .text_xs()
        .text_color(rgb(palette.muted))
        .child(text.into())
}

fn column() -> gpui::Div {
    div().flex().flex_col().flex_shrink_0().gap_2()
}

fn scroll(id: &'static str) -> gpui::Stateful<gpui::Div> {
    column().id(id).flex_1().min_h_0().overflow_y_scroll()
}

fn button(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id)
        .label(label)
        .min_h(px(arcade::TOUCH_TARGET))
        .flex_shrink_0()
}
