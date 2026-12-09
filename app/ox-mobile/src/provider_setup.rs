//! The provider setup checks, kept apart from the GPUI screen so they can be
//! tested on the host.
//!
//! The screen reads the same allowlisted `ReadRows` snapshot as OX Desktop and
//! the web settings page, and adds one custom endpoint with one static model
//! through the signed typed `Edit` request, and edits a provider's visible
//! display name or API endpoint. This module only builds values the protocol
//! already defines: it accepts no key value, imports no raw document and
//! contacts no endpoint. Existing providers keep their fields when a static
//! model or visible value is edited.

use ox_desk_core::{
    reasoning_levels::REASONING_LEVELS,
    settings_protocol::{
        self as protocol, endpoint,
        model::{
            Cell, Changes, Edit, Key, ProbeResult, ProviderEdit, ProviderRow, RowEdit, Snapshot,
            Values,
        },
    },
};
use std::net::IpAddr;
use url::Url;

pub(crate) mod adapter;
pub(crate) mod provider_edit;

/// The wire protocols the host accepts for a provider, in the order the screen
/// offers them.
pub(crate) const WIRE_CHOICES: [&str; 3] = ["responses", "chat_completions", "anthropic_messages"];

/// One provider scalar field projected from the host's registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProviderField<T> {
    Editable(Option<T>),
    Private,
    Unsupported,
    OlderHost,
}

impl<T> ProviderField<T> {
    pub(crate) fn editable(&self) -> Option<Option<&T>> {
        match self {
            Self::Editable(value) => Some(value.as_ref()),
            Self::Private | Self::Unsupported | Self::OlderHost => None,
        }
    }
}

/// One provider from the host's registry, projected to values the phone may
/// show. A private cell becomes `None`; its content never leaves the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProviderView {
    pub id: String,
    pub name: Option<String>,
    pub base_url: Option<String>,
    pub wire_api: Option<String>,
    pub env_key: Option<String>,
    pub wire_api_field: ProviderField<String>,
    pub env_key_field: ProviderField<String>,
    pub discovery: ProviderField<bool>,
    pub models_url: ProviderField<String>,
    pub models: Vec<ModelView>,
    pub adapter: Vec<adapter::Field>,
    pub lossless_input_modalities: bool,
    /// At least one value in this provider is retained on the host.
    pub has_private: bool,
}

impl ProviderView {
    pub(crate) fn discovery_enabled(&self) -> bool {
        matches!(
            self.discovery,
            ProviderField::Editable(Some(true)) | ProviderField::Editable(None)
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModelView {
    pub id: Option<String>,
    pub name: Option<String>,
    pub alias: ModelAlias,
    pub context_window: Option<i64>,
    pub input_types: ModelInputTypes,
    pub reasoning_levels: ModelReasoningLevels,
    pub default_reasoning_effort: ModelDefaultReasoning,
    pub reasoning_mandatory: ModelReasoningMandatory,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ModelDefaultReasoning {
    Editable(Option<String>),
    OlderHost,
    Private,
    Custom,
}

impl ModelDefaultReasoning {
    fn read(lossless: bool, value: Option<&Cell>) -> Self {
        match value {
            Some(Cell::Text(level)) if REASONING_LEVELS.contains(&level.as_str()) => {
                Self::Editable(Some(level.clone()))
            }
            Some(Cell::Private) => Self::Private,
            Some(_) => Self::Custom,
            None if lossless => Self::Editable(None),
            None => Self::OlderHost,
        }
    }

    pub(crate) fn editable(&self) -> Option<Option<&str>> {
        match self {
            Self::Editable(value) => Some(value.as_deref()),
            Self::OlderHost | Self::Private | Self::Custom => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModelReasoningMandatory {
    Editable(Option<bool>),
    OlderHost,
    Private,
    Custom,
}

impl ModelReasoningMandatory {
    fn read(lossless: bool, value: Option<&Cell>) -> Self {
        match value {
            Some(Cell::Bool(flag)) => Self::Editable(Some(*flag)),
            Some(Cell::Private) => Self::Private,
            Some(_) => Self::Custom,
            None if lossless => Self::Editable(None),
            None => Self::OlderHost,
        }
    }

    pub(crate) fn editable(self) -> Option<Option<bool>> {
        match self {
            Self::Editable(value) => Some(value),
            Self::OlderHost | Self::Private | Self::Custom => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ModelAlias {
    Unset,
    Text(String),
    Retained,
}

impl ModelAlias {
    fn read(value: Option<&Cell>) -> Self {
        match value {
            None => Self::Unset,
            Some(Cell::Text(alias)) => Self::Text(alias.clone()),
            Some(_) => Self::Retained,
        }
    }

    pub(crate) fn editable_value(&self) -> Option<&str> {
        match self {
            Self::Unset => Some(""),
            Self::Text(alias) => Some(alias),
            Self::Retained => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InputTypes {
    ProviderDefault,
    TextOnly,
    TextAndImages,
}

impl InputTypes {
    fn cell(self) -> Option<Cell> {
        let values = match self {
            Self::ProviderDefault => return None,
            Self::TextOnly => &["text"][..],
            Self::TextAndImages => &["text", "image"][..],
        };
        Some(Cell::List(
            values.iter().map(|value| (*value).into()).collect(),
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModelInputTypes {
    Editable(InputTypes),
    OlderHost,
    Private,
    Custom,
}

impl ModelInputTypes {
    fn read(lossless: bool, value: Option<&Cell>) -> Self {
        if !lossless {
            return Self::OlderHost;
        }
        match value {
            None => Self::Editable(InputTypes::ProviderDefault),
            Some(Cell::List(values)) if values == &["text"] => Self::Editable(InputTypes::TextOnly),
            Some(Cell::List(values)) if values == &["text", "image"] => {
                Self::Editable(InputTypes::TextAndImages)
            }
            Some(Cell::Private) => Self::Private,
            _ => Self::Custom,
        }
    }

    pub fn choice(self) -> Option<InputTypes> {
        match self {
            Self::Editable(choice) => Some(choice),
            _ => None,
        }
    }
}

/// The reasoning levels the host projected for one static model.
///
/// A missing value is the provider default. The host projects a list's visible
/// strings in their saved order; anything else stays on the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ModelReasoningLevels {
    Editable {
        levels: Vec<String>,
        /// The saved model has an explicit `reasoning_efforts` list, even when
        /// that list is empty. Clearing it must remove the key instead of
        /// leaving an empty override.
        explicit: bool,
    },
    OlderHost,
    Private,
    Custom,
}

impl ModelReasoningLevels {
    fn read(lossless: bool, value: Option<&Cell>) -> Self {
        if !lossless {
            // An older host could have hidden a mixed list by dropping its
            // non-string entries, so a visible list is not proof there.
            return Self::OlderHost;
        }
        match value {
            None => Self::Editable {
                levels: Vec::new(),
                explicit: false,
            },
            Some(Cell::List(levels)) if supported_reasoning_levels(levels) => Self::Editable {
                levels: levels.clone(),
                explicit: true,
            },
            Some(Cell::Private) => Self::Private,
            Some(_) => Self::Custom,
        }
    }

    /// The ordered levels to show, or `None` when the value cannot be edited
    /// without losing what the host retained.
    pub(crate) fn editable(&self) -> Option<(&[String], bool)> {
        match self {
            Self::Editable { levels, explicit } => Some((levels, *explicit)),
            Self::OlderHost | Self::Private | Self::Custom => None,
        }
    }
}

fn supported_reasoning_levels(levels: &[String]) -> bool {
    levels
        .iter()
        .all(|level| REASONING_LEVELS.contains(&level.as_str()))
}

/// The values typed into the compact add form.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct NewProvider {
    pub id: String,
    pub name: String,
    pub base_url: String,
    /// One of [`WIRE_CHOICES`]. Empty means the host's default, `responses`.
    pub wire_api: String,
    pub env_key: String,
    pub discovery: bool,
    pub models_url: String,
    pub model_id: String,
    pub model_name: String,
    pub context_window: String,
}

impl NewProvider {
    pub(crate) fn is_empty(&self) -> bool {
        !self.discovery
            && [
                &self.id,
                &self.name,
                &self.base_url,
                &self.wire_api,
                &self.env_key,
                &self.models_url,
                &self.model_id,
                &self.model_name,
                &self.context_window,
            ]
            .into_iter()
            .all(String::is_empty)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProviderPreset {
    pub label: String,
    pub draft: NewProvider,
}

/// Prefill only the settings this form can represent. An adapter override could
/// change how OX talks to a provider, so a template that supplies one does not
/// fit this form.
pub(crate) fn presets(snapshot: &Snapshot) -> Vec<ProviderPreset> {
    snapshot
        .presets
        .iter()
        .filter_map(|(label, row)| {
            if !valid_provider_id(&row.id)
                || row.fields.keys().any(|key| {
                    !matches!(
                        key,
                        Key::Name
                            | Key::BaseUrl
                            | Key::WireApi
                            | Key::CredentialEnv
                            | Key::Discovery
                            | Key::ModelsUrl
                    )
                })
            {
                return None;
            }
            let base_url = text(&row.fields, Key::BaseUrl)?;
            let url = Url::parse(&base_url).ok()?;
            let host = url.host_str()?;
            let loopback = host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback());
            if host == "your-endpoint"
                || !(url.scheme() == "https" || url.scheme() == "http" && loopback)
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return None;
            }
            let models_url = match row.fields.get(&Key::ModelsUrl) {
                None => String::new(),
                Some(Cell::Text(url)) if provider_edit::valid_base_url(url) => {
                    url.trim().to_owned()
                }
                _ => return None,
            };
            let wire_api = match row.fields.get(&Key::WireApi) {
                None => "responses",
                Some(Cell::Text(wire)) if WIRE_CHOICES.contains(&wire.as_str()) => wire,
                _ => return None,
            };
            let discovery = match row.fields.get(&Key::Discovery) {
                Some(Cell::Bool(flag)) => *flag,
                None => false,
                _ => return None,
            };
            let env_key = text(&row.fields, Key::CredentialEnv)
                .filter(|key| valid_env_name(key) && !reserved_env_name(key))
                .unwrap_or_default();
            let mut draft = NewProvider {
                id: row.id.clone(),
                name: text(&row.fields, Key::Name).unwrap_or_default(),
                base_url,
                wire_api: wire_api.to_owned(),
                env_key,
                discovery,
                models_url,
                ..NewProvider::default()
            };
            if let [model] = row.models.as_slice() {
                draft.model_id = text(model, Key::Id)
                    .filter(|id| {
                        // The built-in Custom template uses this example ID.
                        (row.id != "custom" || id != "my-model")
                            && !id.is_empty()
                            && id.len() <= 200
                            && !id.starts_with('-')
                            && !id.chars().any(|ch| {
                                ch.is_control() || ch.is_whitespace() || matches!(ch, '"' | '\\')
                            })
                    })
                    .unwrap_or_default();
            }
            let label = label.trim();
            let label =
                if label.is_empty() || label.len() > 64 || label.chars().any(char::is_control) {
                    row.id.as_str()
                } else {
                    label
                };
            Some(ProviderPreset {
                label: label.to_owned(),
                draft,
            })
        })
        .collect()
}

/// Project the host's registry into safe rows, in file order.
pub(crate) fn providers(snapshot: &Snapshot) -> Vec<ProviderView> {
    snapshot
        .registry
        .as_ref()
        .map(|registry| {
            registry
                .providers
                .iter()
                .map(|provider| view(provider, snapshot))
                .collect()
        })
        .unwrap_or_default()
}

fn view(provider: &ProviderRow, snapshot: &Snapshot) -> ProviderView {
    let mut has_private = provider
        .fields
        .values()
        .any(|cell| matches!(cell, Cell::Private));
    let models: Vec<_> = provider
        .models
        .iter()
        .map(|fields| {
            has_private |= fields.values().any(|cell| matches!(cell, Cell::Private));
            ModelView {
                id: text(fields, Key::Id),
                name: text(fields, Key::Name),
                alias: ModelAlias::read(fields.get(&Key::Alias)),
                context_window: match fields.get(&Key::ContextWindow) {
                    Some(Cell::Integer(value)) => Some(*value),
                    _ => None,
                },
                input_types: ModelInputTypes::read(
                    snapshot.lossless_input_modalities,
                    fields.get(&Key::InputModalities),
                ),
                reasoning_levels: ModelReasoningLevels::read(
                    snapshot.lossless_reasoning_levels,
                    fields.get(&Key::ReasoningEfforts),
                ),
                default_reasoning_effort: ModelDefaultReasoning::read(
                    snapshot.lossless_reasoning_levels,
                    fields.get(&Key::DefaultReasoningEffort),
                ),
                reasoning_mandatory: ModelReasoningMandatory::read(
                    snapshot.lossless_reasoning_levels,
                    fields.get(&Key::ReasoningMandatory),
                ),
            }
        })
        .collect();
    let lossless = snapshot.lossless_provider_scalars;
    let wire_api_field = match provider.fields.get(&Key::WireApi) {
        Some(Cell::Text(wire)) if WIRE_CHOICES.contains(&wire.as_str()) => {
            ProviderField::Editable(Some(wire.clone()))
        }
        Some(Cell::Private) => ProviderField::Private,
        Some(_) => ProviderField::Unsupported,
        None if lossless => ProviderField::Editable(None),
        None => ProviderField::OlderHost,
    };
    let env_key_field = match provider.fields.get(&Key::CredentialEnv) {
        Some(Cell::Text(name))
            if valid_env_name(name.trim()) && !reserved_env_name(name.trim()) =>
        {
            ProviderField::Editable(Some(name.trim().to_owned()))
        }
        Some(Cell::Private) => ProviderField::Private,
        Some(_) => ProviderField::Unsupported,
        None if lossless => ProviderField::Editable(None),
        None => ProviderField::OlderHost,
    };
    let discovery = match provider.fields.get(&Key::Discovery) {
        Some(Cell::Bool(flag)) => ProviderField::Editable(Some(*flag)),
        Some(Cell::Private) => ProviderField::Private,
        Some(_) => ProviderField::Unsupported,
        None if lossless => ProviderField::Editable(None),
        None => ProviderField::OlderHost,
    };
    let models_url = match provider.fields.get(&Key::ModelsUrl) {
        Some(Cell::Text(url)) if provider_edit::valid_base_url(url) => {
            ProviderField::Editable(Some(url.trim().to_owned()))
        }
        Some(Cell::Private) => ProviderField::Private,
        Some(_) => ProviderField::Unsupported,
        None if lossless => ProviderField::Editable(None),
        None => ProviderField::OlderHost,
    };
    ProviderView {
        id: provider.id.clone(),
        name: text(&provider.fields, Key::Name),
        base_url: text(&provider.fields, Key::BaseUrl),
        wire_api: text(&provider.fields, Key::WireApi),
        env_key: text(&provider.fields, Key::CredentialEnv),
        wire_api_field,
        env_key_field,
        discovery,
        models_url,
        models,
        adapter: adapter::project(&provider.fields, snapshot.lossless_provider_scalars),
        lossless_input_modalities: snapshot.lossless_input_modalities,
        has_private,
    }
}

fn text(fields: &Values, key: Key) -> Option<String> {
    match fields.get(&key)? {
        Cell::Text(value) => Some(value.clone()),
        // Private, integer, bool and list cells are not shown in this slice.
        _ => None,
    }
}

/// Build the revision-checked typed request that adds one provider and one
/// static model. The host remains the authority for every rule; the checks
/// here only turn an obvious mistake into a clear message before a request.
pub(crate) fn add_provider(
    revision: &str,
    existing: &[ProviderView],
    add: &NewProvider,
) -> Result<protocol::Request, String> {
    let id = add.id.trim();
    if id.is_empty() {
        return Err("Enter a provider ID.".into());
    }
    if !valid_provider_id(id) {
        return Err(
            "Use lowercase letters, digits, `_` or `-` for the provider ID, and do not start with `-` or `_`."
                .into(),
        );
    }
    if existing.iter().any(|provider| provider.id == id) {
        return Err("A provider with that ID already exists on this host.".into());
    }

    let base_url = add.base_url.trim();
    if base_url.is_empty() {
        return Err("Enter the provider's API endpoint URL.".into());
    }

    let wire = if add.wire_api.trim().is_empty() {
        "responses"
    } else {
        add.wire_api.trim()
    };
    if !WIRE_CHOICES.contains(&wire) {
        return Err("Choose responses, chat_completions or anthropic_messages.".into());
    }

    let env_key = add.env_key.trim();
    if !env_key.is_empty() {
        // This field names where the host finds the key. Rejecting anything
        // that is not an environment variable name also keeps a pasted key
        // value out of the request.
        if !valid_env_name(env_key) {
            return Err(
                "Enter a key environment variable name such as OPENROUTER_API_KEY, not the key value."
                    .into(),
            );
        }
        if reserved_env_name(env_key) {
            return Err("That environment variable is reserved by OX. Choose another name.".into());
        }
    }

    let models_url = add.models_url.trim();
    if !models_url.is_empty() && !provider_edit::valid_base_url(models_url) {
        return Err(
            "Use HTTPS or loopback HTTP for the model catalog URL. Omit credentials, a query string and a fragment."
                .into(),
        );
    }

    let models = if add.discovery && add.model_id.trim().is_empty() {
        Vec::new()
    } else {
        vec![new_model(
            &add.model_id,
            &add.model_name,
            &add.context_window,
            None,
        )?]
    };

    let mut fields = Changes::new();
    if !add.name.trim().is_empty() {
        fields.insert(Key::Name, Some(Cell::Text(add.name.trim().to_owned())));
    }
    fields.insert(Key::BaseUrl, Some(Cell::Text(base_url.to_owned())));
    fields.insert(Key::WireApi, Some(Cell::Text(wire.to_owned())));
    if !env_key.is_empty() {
        fields.insert(Key::CredentialEnv, Some(Cell::Text(env_key.to_owned())));
    }
    fields.insert(Key::Discovery, Some(Cell::Bool(add.discovery)));
    if !models_url.is_empty() {
        fields.insert(Key::ModelsUrl, Some(Cell::Text(models_url.to_owned())));
    }

    let edit = Edit::Providers {
        changes: vec![ProviderEdit {
            row: RowEdit {
                original: None,
                id: Some(id.to_owned()),
                fields,
            },
            models,
        }],
    };
    Ok(protocol::Request::Edit {
        revision: revision.to_owned(),
        edit,
    })
}

/// Append one model to the exact saved provider without resending its fields.
pub(crate) fn add_static_model(
    revision: &str,
    providers: &[ProviderView],
    provider: &str,
    id: &str,
    name: &str,
    context: &str,
    input_types: Option<InputTypes>,
) -> Result<protocol::Request, String> {
    let row = providers
        .iter()
        .find(|row| row.id == provider && !revision.is_empty())
        .ok_or("The provider list changed. Refresh it before adding a model.")?;
    let input_types = input_types.filter(|_| row.lossless_input_modalities);
    let model = new_model(id, name, context, input_types)?;
    if row.models.iter().any(|saved| saved.id == model.id) {
        return Err("A static model with that ID is already saved for this provider.".into());
    }
    Ok(static_model_request(revision, provider, model))
}

fn new_model(
    id: &str,
    name: &str,
    context: &str,
    input_types: Option<InputTypes>,
) -> Result<RowEdit, String> {
    let id = id.trim();
    if id.is_empty() {
        return Err("Enter the upstream model ID.".into());
    }
    let mut fields = Changes::new();
    fields.insert(Key::Id, Some(Cell::Text(id.to_owned())));
    let name = name.trim();
    if !name.is_empty() {
        fields.insert(Key::Name, Some(Cell::Text(name.to_owned())));
    }
    if let Some(context) = context_window(context)? {
        fields.insert(Key::ContextWindow, Some(Cell::Integer(context)));
    }
    if let Some(cell) = input_types.and_then(InputTypes::cell) {
        fields.insert(Key::InputModalities, Some(cell));
    }
    Ok(RowEdit {
        original: None,
        id: Some(id.to_owned()),
        fields,
    })
}

/// Patch only the changed fields of the exact saved model.
#[derive(Default)]
pub(crate) struct StaticModelDraft<'a> {
    pub name: &'a str,
    pub context: &'a str,
    pub input_types: Option<InputTypes>,
    pub alias: Option<&'a str>,
    pub reasoning: Option<&'a str>,
    pub clear_reasoning: bool,
    pub default_reasoning_effort: Option<&'a str>,
    pub reasoning_mandatory: Option<Option<bool>>,
}

pub(crate) fn edit_static_model(
    revision: &str,
    provider: &str,
    original: &ModelView,
    draft: StaticModelDraft<'_>,
) -> Result<protocol::Request, String> {
    let StaticModelDraft {
        name,
        context,
        input_types,
        alias,
        reasoning,
        clear_reasoning,
        default_reasoning_effort,
        reasoning_mandatory,
    } = draft;
    let Some(id) = original.id.as_ref().filter(|id| !id.is_empty()) else {
        return Err("Select a model with a visible ID.".into());
    };
    let name = name.trim();
    let name = (!name.is_empty()).then(|| name.to_owned());
    let context = context_window(context)?;
    let mut fields = Changes::new();
    if name != original.name {
        fields.insert(Key::Name, name.map(Cell::Text));
    }
    if context != original.context_window {
        fields.insert(Key::ContextWindow, context.map(Cell::Integer));
    }
    if let (Some(alias), Some(before)) = (alias, original.alias.editable_value())
        && alias != before
        && alias.trim() != before
    {
        let alias = alias.trim();
        fields.insert(
            Key::Alias,
            (!alias.is_empty()).then(|| Cell::Text(alias.into())),
        );
    }
    if let Some(input_types) = input_types
        && original
            .input_types
            .choice()
            .is_some_and(|before| before != input_types)
    {
        fields.insert(Key::InputModalities, input_types.cell());
    }
    if let Some(reasoning) = reasoning
        && let ModelReasoningLevels::Editable { levels, explicit } = &original.reasoning_levels
    {
        let next = split_reasoning_levels(reasoning);
        if !supported_reasoning_levels(&next) {
            return Err(format!(
                "Choose reasoning levels from {}.",
                REASONING_LEVELS.join(", ")
            ));
        }
        // Explicit empty lists survive unrelated edits. The reset button can
        // remove a saved empty list, and an empty draft clears a nonempty list.
        if next != *levels || (clear_reasoning && *explicit && next.is_empty()) {
            fields.insert(
                Key::ReasoningEfforts,
                (!next.is_empty()).then_some(Cell::List(next)),
            );
        }
    }
    if let (Some(effort), Some(before)) = (
        default_reasoning_effort,
        original.default_reasoning_effort.editable(),
    ) {
        let trimmed = effort.trim();
        let next = if trimmed.is_empty() {
            None
        } else if REASONING_LEVELS.contains(&trimmed) {
            Some(trimmed)
        } else {
            return Err(format!(
                "Choose a default reasoning effort from {}.",
                REASONING_LEVELS.join(", ")
            ));
        };
        if next != before {
            fields.insert(
                Key::DefaultReasoningEffort,
                next.map(|value| Cell::Text(value.to_owned())),
            );
        }
    }
    if let (Some(mandatory), Some(before)) =
        (reasoning_mandatory, original.reasoning_mandatory.editable())
        && mandatory != before
    {
        fields.insert(Key::ReasoningMandatory, mandatory.map(Cell::Bool));
    }
    if fields.is_empty() {
        return Err("Change a model setting before saving.".into());
    }
    Ok(static_model_request(
        revision,
        provider,
        RowEdit {
            original: Some(id.clone()),
            id: Some(id.clone()),
            fields,
        },
    ))
}

fn split_reasoning_levels(text: &str) -> Vec<String> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    text.split(',')
        .map(|level| level.trim().to_owned())
        .collect()
}

/// Remove one reviewed static row. The host matches the first row with this
/// ID, so an ambiguous ID cannot identify a displayed model for removal.
pub(crate) fn remove_static_model(
    reviewed_revision: &str,
    current_revision: &str,
    providers: &[ProviderView],
    provider: &str,
    model: &ModelView,
) -> Option<protocol::Request> {
    if reviewed_revision.is_empty() || reviewed_revision != current_revision {
        return None;
    }
    let id = model.id.as_ref().filter(|id| !id.is_empty())?;
    let row = providers.iter().find(|row| row.id == provider)?;
    let mut matches = row
        .models
        .iter()
        .filter(|saved| saved.id.as_ref() == Some(id));
    (matches.next() == Some(model) && matches.next().is_none()).then(|| {
        static_model_request(
            reviewed_revision,
            provider,
            RowEdit {
                original: Some(id.clone()),
                id: None,
                fields: Changes::new(),
            },
        )
    })
}

fn static_model_request(revision: &str, provider: &str, model: RowEdit) -> protocol::Request {
    protocol::Request::Edit {
        revision: revision.to_owned(),
        edit: Edit::Providers {
            changes: vec![ProviderEdit {
                row: RowEdit {
                    original: Some(provider.to_owned()),
                    id: Some(provider.to_owned()),
                    fields: Changes::new(),
                },
                models: vec![model],
            }],
        },
    }
}

pub(crate) struct ProviderRemoval {
    pub id: String,
    pub revision: String,
}

impl ProviderRemoval {
    pub(crate) fn current<'a>(
        &self,
        providers: &'a [ProviderView],
        revision: &str,
    ) -> Option<&'a ProviderView> {
        if self.revision.is_empty() || self.revision != revision || self.id.is_empty() {
            return None;
        }
        providers.iter().find(|provider| provider.id == self.id)
    }

    pub(crate) fn request(
        &self,
        providers: &[ProviderView],
        revision: &str,
    ) -> Option<protocol::Request> {
        self.current(providers, revision)?;
        Some(protocol::Request::Edit {
            revision: self.revision.clone(),
            edit: Edit::Providers {
                changes: vec![ProviderEdit {
                    row: RowEdit {
                        original: Some(self.id.clone()),
                        id: None,
                        fields: Changes::new(),
                    },
                    models: Vec::new(),
                }],
            },
        })
    }
}

fn context_window(text: &str) -> Result<Option<i64>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    text.trim()
        .parse::<i64>()
        .ok()
        .filter(|value| *value > 0)
        .map(Some)
        .ok_or_else(|| "Context needs a whole number above 0.".into())
}

/// The host's rule for a provider table key.
fn valid_provider_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with(['-', '_'])
        && id
            .bytes()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'_' || ch == b'-')
}

/// The host's `env_key` format rule, which also keeps a key value out of the
/// field by construction.
pub(crate) fn valid_env_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(crate) fn reserved_env_name(name: &str) -> bool {
    matches!(name, "CODEOX_TOKEN" | "OX_GATEWAY_KEY")
}

/// Test the on-disk provider associated with the rendered button.
pub(crate) fn test_saved_provider(
    id: &str,
    rendered_revision: &str,
    current_revision: &str,
    rows: &[ProviderView],
) -> Option<protocol::Request> {
    (!rendered_revision.is_empty()
        && rendered_revision == current_revision
        && rows.iter().any(|row| row.id == id))
    .then(|| protocol::Request::TestProvider {
        id: id.to_owned(),
        revision: rendered_revision.to_owned(),
    })
}

/// Probe the on-disk provider associated with the rendered button, asking the
/// host to check same-origin `/v1` and wire-format variants when the saved
/// endpoint fails. Falls back to `TestProvider` when `base_url` is private.
pub(crate) fn probe_saved_provider(
    id: &str,
    rendered_revision: &str,
    current_revision: &str,
    rows: &[ProviderView],
) -> Option<protocol::Request> {
    if rendered_revision.is_empty() || rendered_revision != current_revision {
        return None;
    }
    let row = rows.iter().find(|row| row.id == id)?;
    if let Some(expected_base_url) = provider_edit::visible_base_url(row) {
        Some(protocol::Request::ProbeProvider {
            id: id.to_owned(),
            revision: rendered_revision.to_owned(),
            expected_base_url: expected_base_url.to_owned(),
        })
    } else {
        Some(protocol::Request::TestProvider {
            id: id.to_owned(),
            revision: rendered_revision.to_owned(),
        })
    }
}

/// Matches Desktop's fallback check for older hosts that do not support `probe_provider`.
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) fn is_unsupported_probe_error(err: &str) -> bool {
    err.contains("Unsupported settings operation")
        || err.contains("Invalid desktop settings request")
        || err.contains("The OX host did not accept this request")
        || (err.contains("unknown variant") && err.contains("probe_provider"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProbeSummary {
    Matched { message: String },
    Detected { message: String, probe: ProbeResult },
}

pub(crate) fn summarize_probe(probe: ProbeResult, discovery_on: bool) -> ProbeSummary {
    let count = probe.models.len();
    let unit = if count == 1 { "model" } else { "models" };
    if probe.matched_saved {
        let message = if !discovery_on && count > 0 {
            format!(
                "Connection verified. Found {count} {unit}, but model discovery is off. Turn on Discover models to use them automatically."
            )
        } else {
            format!("Connection verified. Discovered {count} {unit}.")
        };
        ProbeSummary::Matched { message }
    } else {
        let message = format!(
            "Saved endpoint did not respond, but found {count} {unit} at {} ({}). Tap \"Use detected endpoint\" to apply it.",
            probe.base_url,
            endpoint::wire_label(&probe.wire_api),
        );
        ProbeSummary::Detected { message, probe }
    }
}

/// Build the typed `Edit::Providers` patch applying the host's probe-detected
/// `base_url` and `wire_api` to the exact rendered provider revision.
pub(crate) fn apply_probe_fix(
    id: &str,
    rendered_revision: &str,
    current_revision: &str,
    rows: &[ProviderView],
    probe: &ProbeResult,
) -> Option<protocol::Request> {
    if rendered_revision.is_empty() || rendered_revision != current_revision {
        return None;
    }
    let row = rows.iter().find(|row| row.id == id)?;
    let next_url = probe.base_url.trim();
    let next_wire = probe.wire_api.trim();
    if !provider_edit::valid_base_url(next_url) || !WIRE_CHOICES.contains(&next_wire) {
        return None;
    }
    let mut fields = Changes::new();
    if row.base_url.as_deref().map(str::trim) != Some(next_url) {
        fields.insert(Key::BaseUrl, Some(Cell::Text(next_url.to_owned())));
    }
    let current_wire = row.wire_api.as_deref().unwrap_or("responses");
    if current_wire != next_wire {
        fields.insert(Key::WireApi, Some(Cell::Text(next_wire.to_owned())));
    }
    if fields.is_empty() {
        return None;
    }
    Some(protocol::Request::Edit {
        revision: rendered_revision.to_owned(),
        edit: Edit::Providers {
            changes: vec![ProviderEdit {
                row: RowEdit {
                    original: Some(id.to_owned()),
                    id: Some(id.to_owned()),
                    fields,
                },
                models: Vec::new(),
            }],
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn snapshot(value: Value) -> Snapshot {
        serde_json::from_value(value).expect("synthetic snapshot")
    }

    fn refused(result: Result<protocol::Request, String>) -> String {
        result.err().expect("the request must be refused")
    }

    fn registry(providers: Value) -> Snapshot {
        snapshot(json!({
            "version": 1,
            "revisions": {"registry": "revision-1", "favorites": "", "legacy": "", "keys": ""},
            "registry": {"providers": providers, "search": {}},
            "legacy": null,
            "favorites": [],
            "credentials": [],
            "models": [],
            "api_provider": null,
            "chatgpt_account": null,
            "claude_account": false,
            "presets": [],
            "issues": [],
            "yolo_grant_projects": []
        }))
    }

    #[test]
    fn older_read_rows_without_presets_still_loads_the_registry() {
        let mut wire = serde_json::to_value(registry(json!([{
            "id":"saved", "fields":{}, "models":[]
        }])))
        .unwrap();
        wire.as_object_mut().unwrap().remove("presets");
        let old = snapshot(wire);
        assert_eq!(providers(&old)[0].id, "saved");
        assert!(presets(&old).is_empty());
    }

    fn preset(id: &str, base_url: &str) -> ProviderRow {
        ProviderRow {
            id: id.into(),
            fields: [
                (Key::BaseUrl, Cell::Text(base_url.into())),
                (Key::WireApi, Cell::Text("responses".into())),
                (Key::CredentialEnv, Cell::Text("EXAMPLE_API_KEY".into())),
                (Key::Discovery, Cell::Bool(true)),
            ]
            .into(),
            models: Vec::new(),
        }
    }

    #[test]
    fn presets_with_connection_options_the_form_cannot_preserve_are_omitted() {
        let source = "https://models.example.invalid/v1";
        let mut catalog = preset("catalog", source);
        catalog
            .fields
            .insert(Key::ModelsUrl, Cell::Text(format!("{source}/catalog")));
        let mut versioned = preset("versioned", source);
        versioned
            .fields
            .insert(Key::AnthropicVersion, Cell::Text("2026-10-21".into()));
        let mut private = preset("private", source);
        private.fields.insert(Key::BaseUrl, Cell::Private);
        let mut unknown_wire = preset("unknown-wire", source);
        unknown_wire
            .fields
            .insert(Key::WireApi, Cell::Text("future-api".into()));
        let mut snapshot = registry(json!([]));
        snapshot.presets = [
            catalog,
            versioned,
            private,
            unknown_wire,
            preset("placeholder", "https://YOUR-ENDPOINT/v1"),
            preset(
                "user-info",
                "https://fixture:private@models.example.invalid/v1",
            ),
            preset("query", "https://models.example.invalid/v1?key=private"),
            preset("fragment", "https://models.example.invalid/v1#private"),
            preset("remote-http", "http://models.example.invalid/v1"),
            preset("loopback", "http://127.0.0.1:9/v1"),
            preset("ready", source),
        ]
        .into_iter()
        .map(|row| (row.id.clone(), row))
        .collect();
        let choices = presets(&snapshot);
        assert_eq!(
            choices
                .iter()
                .map(|p| p.draft.id.as_str())
                .collect::<Vec<_>>(),
            ["catalog", "loopback", "ready"]
        );
        assert_eq!(choices[0].draft.models_url, format!("{source}/catalog"));
        assert!(choices[0].draft.discovery);
    }

    #[test]
    fn preset_drafts_only_copy_visible_valid_names_and_a_single_real_model() {
        let mut snapshot = registry(json!([]));
        let model = |id: Cell| Values::from([(Key::Id, id)]);
        let mut ready = preset("ready", "https://models.example.invalid/v1");
        ready.models.push(model(Cell::Text("fixture/given".into())));
        let mut custom = preset("custom", "http://127.0.0.1:9/v1");
        custom.models.push(model(Cell::Text("my-model".into())));
        custom
            .fields
            .insert(Key::CredentialEnv, Cell::Text("OX_GATEWAY_KEY".into()));
        let mut multiple = ready.clone();
        multiple.id = "multiple".into();
        multiple
            .models
            .push(model(Cell::Text("fixture/another".into())));
        multiple.fields.insert(Key::CredentialEnv, Cell::Private);
        let mut hidden_model = ready.clone();
        hidden_model.id = "hidden-model".into();
        hidden_model.models = vec![model(Cell::Private)];
        hidden_model
            .fields
            .insert(Key::CredentialEnv, Cell::Text("sk-fixture-private".into()));
        snapshot.presets = [ready, custom, multiple, hidden_model]
            .into_iter()
            .map(|row| (row.id.clone(), row))
            .collect();
        let choices = presets(&snapshot);
        assert_eq!(choices[0].draft.model_id, "fixture/given");
        assert_eq!(choices[0].draft.env_key, "EXAMPLE_API_KEY");
        assert!(choices[0].draft.discovery);
        for preset in &choices[1..] {
            assert!(preset.draft.env_key.is_empty());
            assert!(preset.draft.model_id.is_empty());
            // With discovery turned off and no static model, add_provider refuses.
            let mut static_only = preset.draft.clone();
            static_only.discovery = false;
            assert!(add_provider("r1", &[], &static_only).is_err());
            // With discovery enabled from the preset, a static model is optional.
            assert!(add_provider("r1", &[], &preset.draft).is_ok());
        }
        let request =
            serde_json::to_value(add_provider("r1", &[], &choices[0].draft).unwrap()).unwrap();
        assert_eq!(
            request["edit"]["changes"][0]["row"]["fields"]["discovery"],
            json!({"type":"bool", "value":true})
        );
    }

    #[test]
    fn any_user_draft_field_including_the_default_wire_prevents_prefill() {
        assert!(NewProvider::default().is_empty());
        assert!(
            !NewProvider {
                model_name: " ".into(),
                ..NewProvider::default()
            }
            .is_empty()
        );
        assert!(
            !NewProvider {
                wire_api: "responses".into(),
                ..NewProvider::default()
            }
            .is_empty()
        );
    }

    #[test]
    fn a_provider_projection_shows_safe_values_and_hides_private_ones() {
        let snapshot = registry(json!([{
            "id": "local_gateway",
            "fields": {
                "name": {"type": "text", "value": "Local gateway"},
                "base_url": {"type": "private"},
                "wire_api": {"type": "text", "value": "chat_completions"},
                "env_key": {"type": "text", "value": "LOCAL_API_KEY"},
                "discovery": {"type": "bool", "value": false}
            },
            "models": [{
                "id": {"type": "text", "value": "qwen3"},
                "name": {"type": "private"},
                "context_window": {"type": "integer", "value": 131072}
            }]
        }]));

        let rows = providers(&snapshot);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.id, "local_gateway");
        assert_eq!(row.name.as_deref(), Some("Local gateway"));
        assert_eq!(row.base_url, None, "a private URL is never shown");
        assert_eq!(row.wire_api.as_deref(), Some("chat_completions"));
        assert_eq!(row.env_key.as_deref(), Some("LOCAL_API_KEY"));
        assert!(row.has_private);
        assert_eq!(row.models.len(), 1);
        assert_eq!(row.models[0].id.as_deref(), Some("qwen3"));
        assert_eq!(row.models[0].name, None);
        assert_eq!(row.models[0].context_window, Some(131072));
    }

    #[test]
    fn a_connection_test_is_bound_to_a_saved_provider_and_its_rendered_revision() {
        let snapshot = registry(json!([{"id": "fixture", "fields": {}, "models": []}]));
        let rows = providers(&snapshot);
        let current = &snapshot.revisions.registry;
        let request = test_saved_provider("fixture", current, current, &rows).unwrap();
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            json!({"action": "test_provider", "id": "fixture", "revision": "revision-1"})
        );
        assert!(test_saved_provider("unsaved", current, current, &rows).is_none());
        assert!(test_saved_provider("fixture", "old-revision", current, &rows).is_none());
        assert!(test_saved_provider("fixture", "", "", &rows).is_none());
    }

    #[test]
    fn an_unreadable_registry_projects_no_rows() {
        let snapshot = snapshot(json!({
            "version": 1,
            "revisions": {"registry": "", "favorites": "", "legacy": "", "keys": ""},
            "legacy": null,
            "favorites": [],
            "credentials": [],
            "models": [],
            "api_provider": null,
            "chatgpt_account": null,
            "claude_account": false,
            "presets": [],
            "issues": ["Could not read provider settings."],
            "yolo_grant_projects": []
        }));
        assert!(providers(&snapshot).is_empty());
    }

    #[test]
    fn a_static_model_append_patches_only_the_exact_saved_provider() {
        let snapshot = registry(json!([
            {
                "id": "fixture",
                "fields": {
                    "base_url": {"type": "private"},
                    "discovery": {"type": "bool", "value": true}
                },
                "models": [{"id": {"type": "text", "value": "existing"}}],
            },
            {
                "id": "other",
                "fields": {},
                "models": [{"id": {"type": "text", "value": "vendor/new"}}],
            }
        ]));
        let rows = providers(&snapshot);
        let revision = &snapshot.revisions.registry;
        let request = add_static_model(
            revision,
            &rows,
            "fixture",
            " vendor/new ",
            " Display ",
            " 65536 ",
            None,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            json!({
                "action": "edit",
                "revision": "revision-1",
                "edit": {
                    "section": "providers",
                    "changes": [{
                        "row": {"original": "fixture", "id": "fixture", "fields": {}},
                        "models": [{
                            "original": null,
                            "id": "vendor/new",
                            "fields": {
                                "id": {"type": "text", "value": "vendor/new"},
                                "name": {"type": "text", "value": "Display"},
                                "context_window": {"type": "integer", "value": 65536},
                            },
                        }],
                    }],
                },
            }),
        );

        for (revision, provider, id, context) in [
            ("", "fixture", "vendor/new", ""),
            (revision, "Fixture", "vendor/new", ""),
            (revision, "fixture", " existing ", ""),
            (revision, "fixture", " ", ""),
            (revision, "fixture", "vendor/new", "0"),
            (revision, "fixture", "vendor/new", "1.5"),
        ] {
            assert!(add_static_model(revision, &rows, provider, id, "", context, None).is_err());
        }

        let minimal =
            add_static_model(revision, &rows, "fixture", "vendor/new", "", "", None).unwrap();
        let minimal = serde_json::to_value(minimal).unwrap();
        assert_eq!(
            minimal["edit"]["changes"][0]["models"][0]["fields"],
            json!({"id": {"type": "text", "value": "vendor/new"}}),
        );
    }

    #[test]
    fn a_static_model_edit_targets_the_original_row_with_only_changed_fields() {
        let original = ModelView {
            id: Some("provider-model".into()),
            name: Some("Before".into()),
            alias: ModelAlias::Unset,
            context_window: Some(42000),
            input_types: ModelInputTypes::Editable(InputTypes::TextAndImages),
            reasoning_levels: ModelReasoningLevels::Editable {
                levels: Vec::new(),
                explicit: false,
            },
            default_reasoning_effort: ModelDefaultReasoning::Editable(None),
            reasoning_mandatory: ModelReasoningMandatory::Editable(None),
        };
        let request = edit_static_model(
            "r1",
            "fixture",
            &original,
            StaticModelDraft {
                name: "After",
                context: "42000",
                input_types: Some(InputTypes::TextAndImages),
                ..StaticModelDraft::default()
            },
        )
        .unwrap();
        let protocol::Request::Edit {
            revision,
            edit: Edit::Providers { changes },
        } = request
        else {
            panic!("expected a typed provider edit");
        };
        assert_eq!(revision, "r1");
        let [provider] = changes.as_slice() else {
            panic!("expected one provider")
        };
        assert_eq!(provider.row.original.as_deref(), Some("fixture"));
        assert_eq!(provider.row.id, provider.row.original);
        assert!(provider.row.fields.is_empty());
        let [model] = provider.models.as_slice() else {
            panic!("expected one model")
        };
        assert_eq!(model.original.as_deref(), Some("provider-model"));
        assert_eq!(model.id, model.original);
        assert_eq!(model.fields.len(), 1);
        assert!(matches!(&model.fields[&Key::Name], Some(Cell::Text(name)) if name == "After"));
        assert!(
            edit_static_model(
                "r1",
                "fixture",
                &original,
                StaticModelDraft {
                    name: "Before",
                    context: "42000",
                    ..StaticModelDraft::default()
                }
            )
            .is_err()
        );
        assert!(
            edit_static_model(
                "r1",
                "fixture",
                &original,
                StaticModelDraft {
                    name: "Before",
                    context: "-3",
                    ..StaticModelDraft::default()
                }
            )
            .is_err()
        );
    }

    #[test]
    fn an_alias_can_be_set_replaced_or_cleared_without_editing_other_fields() {
        for (before, input, expected) in [
            (
                None,
                " short-name ",
                json!({"type":"text","value":"short-name"}),
            ),
            (
                Some("old-name"),
                "new-name",
                json!({"type":"text","value":"new-name"}),
            ),
            (Some("old-name"), " ", Value::Null),
            (None, "sk-local", json!({"type":"text","value":"sk-local"})),
        ] {
            let original = ModelView {
                id: Some("provider-model".into()),
                name: None,
                alias: before.map_or(ModelAlias::Unset, |alias| ModelAlias::Text(alias.into())),
                context_window: None,
                input_types: ModelInputTypes::OlderHost,
                reasoning_levels: ModelReasoningLevels::Editable {
                    levels: Vec::new(),
                    explicit: false,
                },
                default_reasoning_effort: ModelDefaultReasoning::OlderHost,
                reasoning_mandatory: ModelReasoningMandatory::OlderHost,
            };
            let request = edit_static_model(
                "r1",
                "fixture",
                &original,
                StaticModelDraft {
                    alias: Some(input),
                    ..StaticModelDraft::default()
                },
            )
            .unwrap();
            assert_eq!(model_fields(request), json!({"alias": expected}));
        }
    }

    #[test]
    fn private_and_unsupported_model_aliases_are_never_sent_back() {
        let snapshot = registry(json!([{
            "id": "fixture",
            "fields": {},
            "models": [
                {"id": {"type": "text", "value": "private"}, "alias": {"type": "private"}},
                {"id": {"type": "text", "value": "unsupported"}, "alias": {"type": "integer", "value": 7}},
                {"id": {"type": "text", "value": "visible"}, "alias": {"type": "text", "value": "current"}},
                {"id": {"type": "text", "value": "default"}}
            ]
        }]));
        let rows = providers(&snapshot);
        let models = &rows[0].models;
        assert_eq!(models[2].alias.editable_value(), Some("current"));
        assert_eq!(models[3].alias.editable_value(), Some(""));
        for model in &models[..2] {
            assert_eq!(model.alias.editable_value(), None);
            let request = edit_static_model(
                "r1",
                "fixture",
                model,
                StaticModelDraft {
                    name: "New label",
                    alias: Some("new-alias"),
                    ..StaticModelDraft::default()
                },
            )
            .unwrap();
            assert_eq!(
                model_fields(request),
                json!({"name":{"type":"text","value":"New label"}})
            );
        }
        assert!(
            edit_static_model(
                "r1",
                "fixture",
                &models[2],
                StaticModelDraft {
                    alias: Some(" current "),
                    ..StaticModelDraft::default()
                }
            )
            .is_err()
        );
        assert!(
            edit_static_model(
                "r1",
                "fixture",
                &models[3],
                StaticModelDraft {
                    alias: Some(""),
                    ..StaticModelDraft::default()
                }
            )
            .is_err()
        );
    }

    #[test]
    fn static_model_removal_needs_one_visible_exact_match_at_the_reviewed_revision() {
        let snapshot = registry(json!([
            {"id": "fixture", "fields": {}, "models": [
                {"id": {"type": "text", "value": "vendor/model"}},
                {"id": {"type": "private"}}
            ]},
            {"id": "other", "fields": {}, "models": [
                {"id": {"type": "text", "value": "vendor/model"}}
            ]}
        ]));
        assert!(!snapshot.lossless_input_modalities);
        let mut rows = providers(&snapshot);
        let revision = &snapshot.revisions.registry;
        let model = rows[0].models[0].clone();
        let request = remove_static_model(revision, revision, &rows, "fixture", &model).unwrap();
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            json!({
                "action": "edit",
                "revision": "revision-1",
                "edit": {"section": "providers", "changes": [{
                    "row": {"original": "fixture", "id": "fixture", "fields": {}},
                    "models": [{"original": "vendor/model", "id": null, "fields": {}}]
                }]}
            })
        );
        assert!(remove_static_model(revision, "changed", &rows, "fixture", &model).is_none());
        assert!(remove_static_model("", "", &rows, "fixture", &model).is_none());
        assert!(remove_static_model(revision, revision, &rows, "missing", &model).is_none());
        assert!(
            remove_static_model(revision, revision, &rows, "fixture", &rows[0].models[1]).is_none()
        );
        rows[0].models.push(model.clone());
        assert!(remove_static_model(revision, revision, &rows, "fixture", &model).is_none());
    }

    #[test]
    fn provider_removal_sends_only_the_exact_reviewed_registry_row() {
        let snapshot = registry(json!([
            {"id":"saved", "fields":{"base_url":{"type":"private"}},
             "models":[{"id":{"type":"text", "value":"orchard"}}]},
            {"id":"other", "fields":{}, "models":[]}
        ]));
        let rows = providers(&snapshot);
        let revision = &snapshot.revisions.registry;
        let mut target = ProviderRemoval {
            id: "saved".into(),
            revision: revision.clone(),
        };
        assert_eq!(target.current(&rows, revision).unwrap().models.len(), 1);
        assert_eq!(
            serde_json::to_value(target.request(&rows, revision).unwrap()).unwrap(),
            json!({
                "action": "edit",
                "revision": "revision-1",
                "edit": {"section": "providers", "changes": [{
                    "row": {"original": "saved", "id": null, "fields": {}},
                    "models": []
                }]}
            })
        );
        assert!(target.request(&rows, "changed").is_none());
        assert!(target.request(&[], revision).is_none());
        target.id = "Saved".into();
        assert!(target.request(&rows, revision).is_none());
    }

    fn input_types_snapshot(input_types: Option<Cell>, lossless: bool) -> Snapshot {
        let mut snapshot = registry(json!([{
            "id": "fixture", "fields": {}, "models": [{"id": {"type":"text", "value":"saved"}}]
        }]));
        snapshot.lossless_input_modalities = lossless;
        if let Some(cell) = input_types {
            snapshot.registry.as_mut().unwrap().providers[0].models[0]
                .insert(Key::InputModalities, cell);
        }
        snapshot
    }

    fn model_fields(request: protocol::Request) -> Value {
        serde_json::to_value(request).unwrap()["edit"]["changes"][0]["models"][0]["fields"].clone()
    }

    #[test]
    fn unsupported_or_noncanonical_input_types_are_never_replaced_by_mobile() {
        let legacy = registry(json!([{
            "id":"fixture", "fields": {}, "models": [
                {"id":{"type":"text","value":"missing"}},
                {"id":{"type":"text","value":"lossy-array"},
                 "input_modalities":{"type":"list","value":["text"]}}
            ]
        }]));
        assert!(!legacy.lossless_input_modalities);
        let legacy = providers(&legacy);
        let mut protected: Vec<_> = legacy[0]
            .models
            .iter()
            .cloned()
            .map(|model| (model, ModelInputTypes::OlderHost))
            .collect();
        let lists = [
            vec![],
            vec!["image"],
            vec!["image", "text"],
            vec!["text", "text", "image"],
            vec!["text", "image", "future"],
        ];
        let cells = lists
            .into_iter()
            .map(|values| {
                (
                    Cell::List(values.into_iter().map(str::to_owned).collect()),
                    ModelInputTypes::Custom,
                )
            })
            .chain([
                (Cell::Private, ModelInputTypes::Private),
                (Cell::Text("text".into()), ModelInputTypes::Custom),
            ]);
        for (cell, expected) in cells {
            let mut rows = providers(&input_types_snapshot(Some(cell), true));
            protected.push((rows.remove(0).models.remove(0), expected));
        }
        for (model, expected) in protected {
            assert_eq!(model.input_types, expected);
            assert!(model.input_types.choice().is_none());
            for choice in [InputTypes::ProviderDefault, InputTypes::TextOnly] {
                let request = edit_static_model(
                    "revision-1",
                    "fixture",
                    &model,
                    StaticModelDraft {
                        name: "New name",
                        input_types: Some(choice),
                        ..StaticModelDraft::default()
                    },
                )
                .unwrap();
                assert_eq!(
                    model_fields(request),
                    json!({"name":{"type":"text","value":"New name"}})
                );
            }
        }
    }

    #[test]
    fn canonical_input_type_edits_use_a_list_or_explicit_removal() {
        for (before, after, expected) in [
            (
                InputTypes::ProviderDefault,
                InputTypes::TextOnly,
                json!({"type":"list","value":["text"]}),
            ),
            (
                InputTypes::TextOnly,
                InputTypes::TextAndImages,
                json!({"type":"list","value":["text","image"]}),
            ),
            (
                InputTypes::TextAndImages,
                InputTypes::ProviderDefault,
                Value::Null,
            ),
        ] {
            let snapshot = input_types_snapshot(before.cell(), true);
            let rows = providers(&snapshot);
            let model = &rows[0].models[0];
            assert_eq!(model.input_types.choice(), Some(before));
            let request = edit_static_model(
                &snapshot.revisions.registry,
                "fixture",
                model,
                StaticModelDraft {
                    input_types: Some(after),
                    ..StaticModelDraft::default()
                },
            )
            .unwrap();
            assert_eq!(model_fields(request), json!({"input_modalities":expected}));
        }
    }

    fn reasoning_snapshot(cell: Option<Cell>, lossless: bool) -> Snapshot {
        let mut snapshot = registry(json!([{
            "id": "fixture", "fields": {}, "models": [{"id": {"type":"text", "value":"saved"}}]
        }]));
        snapshot.lossless_reasoning_levels = lossless;
        if let Some(cell) = cell {
            snapshot.registry.as_mut().unwrap().providers[0].models[0]
                .insert(Key::ReasoningEfforts, cell);
        }
        snapshot
    }

    fn reasoning_edit(
        snapshot: &Snapshot,
        model: &ModelView,
        text: Option<&str>,
        clear: bool,
    ) -> Result<protocol::Request, String> {
        edit_static_model(
            &snapshot.revisions.registry,
            "fixture",
            model,
            StaticModelDraft {
                reasoning: text,
                clear_reasoning: clear,
                ..StaticModelDraft::default()
            },
        )
    }

    #[test]
    fn static_model_reasoning_levels_keep_order_and_clear_the_explicit_override() {
        let snapshot =
            reasoning_snapshot(Some(Cell::List(vec!["high".into(), "low".into()])), true);
        let rows = providers(&snapshot);
        let model = &rows[0].models[0];
        let (levels, explicit) = model.reasoning_levels.editable().unwrap();
        assert_eq!(levels, &["high".to_owned(), "low".to_owned()][..]);
        assert!(explicit);

        let request = reasoning_edit(&snapshot, model, Some("max, none , medium"), false).unwrap();
        assert_eq!(
            model_fields(request),
            json!({"reasoning_efforts":{"type":"list","value":["max","none","medium"]}})
        );
        let request = reasoning_edit(&snapshot, model, Some("  "), false).unwrap();
        assert_eq!(
            model_fields(request),
            json!({"reasoning_efforts": Value::Null})
        );

        // An explicit empty list still has a key to remove. Without the clear
        // control the unchanged blank field is not an edit.
        let empty = reasoning_snapshot(Some(Cell::List(Vec::new())), true);
        let rows = providers(&empty);
        let model = &rows[0].models[0];
        let (levels, explicit) = model.reasoning_levels.editable().unwrap();
        assert!(levels.is_empty());
        assert!(explicit);
        assert!(reasoning_edit(&empty, model, Some(""), false).is_err());
        let request = reasoning_edit(&empty, model, Some(""), true).unwrap();
        assert_eq!(
            model_fields(request),
            json!({"reasoning_efforts": Value::Null})
        );

        // A missing list is the provider default. It gains a list only when
        // the user types one, and clearing it is a no-op.
        let absent = reasoning_snapshot(None, true);
        let rows = providers(&absent);
        let model = &rows[0].models[0];
        let (levels, explicit) = model.reasoning_levels.editable().unwrap();
        assert!(levels.is_empty());
        assert!(!explicit);
        assert!(reasoning_edit(&absent, model, Some(""), false).is_err());
        assert!(reasoning_edit(&absent, model, Some(""), true).is_err());
        let error = reasoning_edit(&absent, model, Some("high, not-a-level"), false)
            .err()
            .expect("unsupported input is refused locally");
        assert!(error.contains("Choose reasoning levels from"));
        assert!(!error.contains("not-a-level"));
        let request = reasoning_edit(&absent, model, Some("low, high"), false).unwrap();
        assert_eq!(
            model_fields(request),
            json!({"reasoning_efforts":{"type":"list","value":["low","high"]}})
        );
    }

    #[test]
    fn old_private_or_unfamiliar_reasoning_levels_are_never_replaced() {
        for (cell, lossless) in [
            (Cell::List(vec!["low".into()]), false),
            (Cell::Private, true),
            (Cell::Text("low".into()), true),
            (Cell::Integer(7), true),
            (Cell::List(vec!["low".into(), "future".into()]), true),
            (Cell::List(vec![" future".into()]), true),
            (Cell::List(vec!["low,".into()]), true),
            (Cell::List(vec!["".into()]), true),
        ] {
            let snapshot = reasoning_snapshot(Some(cell), lossless);
            let rows = providers(&snapshot);
            let model = &rows[0].models[0];
            assert!(model.reasoning_levels.editable().is_none());
            let request = edit_static_model(
                &snapshot.revisions.registry,
                "fixture",
                model,
                StaticModelDraft {
                    name: "New name",
                    reasoning: Some("high"),
                    clear_reasoning: true,
                    ..StaticModelDraft::default()
                },
            )
            .unwrap();
            assert_eq!(
                model_fields(request),
                json!({"name":{"type":"text","value":"New name"}}),
                "an unknown reasoning projection must stay on the host"
            );
        }
    }

    #[test]
    fn new_static_models_only_send_an_explicit_supported_list() {
        for (lossless, choice, expected) in [
            (true, InputTypes::ProviderDefault, None),
            (false, InputTypes::TextAndImages, None),
            (
                true,
                InputTypes::TextOnly,
                Some(json!({"type":"list","value":["text"]})),
            ),
            (
                true,
                InputTypes::TextAndImages,
                Some(json!({"type":"list","value":["text","image"]})),
            ),
        ] {
            let snapshot = input_types_snapshot(None, lossless);
            let request = add_static_model(
                &snapshot.revisions.registry,
                &providers(&snapshot),
                "fixture",
                "new",
                "",
                "",
                Some(choice),
            )
            .unwrap();
            assert_eq!(
                model_fields(request).get("input_modalities"),
                expected.as_ref()
            );
        }
    }

    #[test]
    fn an_added_provider_is_one_typed_edit_at_the_loaded_revision() {
        let form = NewProvider {
            id: "my_endpoint".into(),
            name: "My endpoint".into(),
            base_url: "https://models.example.test/v1".into(),
            wire_api: "anthropic_messages".into(),
            env_key: "MY_ENDPOINT_API_KEY".into(),
            discovery: false,
            models_url: String::new(),
            model_id: "model-1".into(),
            model_name: "Model One".into(),
            context_window: "65536".into(),
        };
        let request = add_provider("revision-1", &[], &form).unwrap();
        let value = serde_json::to_value(&request).unwrap();

        assert_eq!(value["action"], "edit");
        assert_eq!(value["revision"], "revision-1");
        assert_eq!(value["edit"]["section"], "providers");
        let change = &value["edit"]["changes"][0];
        assert_eq!(change["row"]["original"], Value::Null);
        assert_eq!(change["row"]["id"], "my_endpoint");
        assert_eq!(
            change["row"]["fields"]["name"],
            json!({"type": "text", "value": "My endpoint"})
        );
        assert_eq!(
            change["row"]["fields"]["base_url"],
            json!({"type": "text", "value": "https://models.example.test/v1"})
        );
        assert_eq!(
            change["row"]["fields"]["wire_api"],
            json!({"type": "text", "value": "anthropic_messages"})
        );
        assert_eq!(
            change["row"]["fields"]["env_key"],
            json!({"type": "text", "value": "MY_ENDPOINT_API_KEY"})
        );
        assert_eq!(
            change["row"]["fields"]["discovery"],
            json!({"type": "bool", "value": false}),
            "the phone adds static models only"
        );
        let model = &change["models"][0];
        assert_eq!(model["original"], Value::Null);
        assert_eq!(model["id"], "model-1");
        assert_eq!(
            model["fields"]["context_window"],
            json!({"type": "integer", "value": 65536})
        );
    }

    #[test]
    fn the_host_validates_the_endpoint_without_client_rewriting() {
        let form = NewProvider {
            id: "local".into(),
            base_url: "HTTPS://example.test/v1".into(),
            model_id: "m".into(),
            ..NewProvider::default()
        };
        let request = serde_json::to_value(add_provider("", &[], &form).unwrap()).unwrap();
        assert!(request.to_string().contains("HTTPS://example.test/v1"));
    }

    #[test]
    fn a_duplicate_provider_id_is_refused_before_the_host_is_asked() {
        let snapshot = registry(json!([{
            "id": "existing",
            "fields": {"base_url": {"type": "text", "value": "https://example.test/v1"}},
            "models": []
        }]));
        let form = NewProvider {
            id: "existing".into(),
            base_url: "https://other.example.test/v1".into(),
            model_id: "m".into(),
            ..NewProvider::default()
        };
        let error = refused(add_provider("revision-1", &providers(&snapshot), &form));
        assert!(error.contains("already exists"), "{error}");
    }

    #[test]
    fn each_required_field_is_named_in_its_refusal() {
        let base = NewProvider {
            id: "provider".into(),
            base_url: "https://example.test/v1".into(),
            model_id: "model".into(),
            ..NewProvider::default()
        };

        let mut form = base.clone();
        form.id.clear();
        assert!(refused(add_provider("", &[], &form)).contains("provider ID"));

        let mut form = base.clone();
        form.base_url.clear();
        assert!(refused(add_provider("", &[], &form)).contains("endpoint"));

        let mut form = base;
        form.model_id.clear();
        assert!(refused(add_provider("", &[], &form)).contains("model ID"));
    }

    #[test]
    fn the_key_field_accepts_a_name_and_refuses_a_pasted_key_value() {
        let mut form = NewProvider {
            id: "provider".into(),
            base_url: "https://example.test/v1".into(),
            model_id: "model".into(),
            env_key: "PROVIDER_API_KEY".into(),
            ..NewProvider::default()
        };
        assert!(add_provider("", &[], &form).is_ok());

        form.env_key = "sk-ant-secret-value".into();
        let error = refused(add_provider("", &[], &form));
        assert!(error.contains("not the key value"), "{error}");
    }

    #[test]
    fn an_unsupported_protocol_is_refused() {
        let form = NewProvider {
            id: "provider".into(),
            base_url: "https://example.test/v1".into(),
            model_id: "model".into(),
            wire_api: "grpc".into(),
            ..NewProvider::default()
        };
        assert!(add_provider("", &[], &form).is_err());
    }

    #[test]
    fn a_missing_context_window_is_left_to_the_host_default() {
        let form = NewProvider {
            id: "provider".into(),
            base_url: "https://example.test/v1".into(),
            model_id: "model".into(),
            ..NewProvider::default()
        };
        let value = serde_json::to_value(add_provider("", &[], &form).unwrap()).unwrap();
        let fields = &value["edit"]["changes"][0]["models"][0]["fields"];
        assert!(fields.get("context_window").is_none());
    }

    #[test]
    fn add_provider_supports_discovery_toggle_and_models_url() {
        let form = NewProvider {
            id: "openrouter".into(),
            name: "OpenRouter".into(),
            base_url: "https://openrouter.ai/api/v1".into(),
            wire_api: "chat_completions".into(),
            env_key: "OPENROUTER_API_KEY".into(),
            discovery: true,
            models_url: "https://openrouter.ai/api/v1/models".into(),
            model_id: String::new(),
            model_name: String::new(),
            context_window: String::new(),
        };
        let value = serde_json::to_value(add_provider("r1", &[], &form).unwrap()).unwrap();
        let change = &value["edit"]["changes"][0];
        assert_eq!(
            change["row"]["fields"]["discovery"],
            json!({"type": "bool", "value": true})
        );
        assert_eq!(
            change["row"]["fields"]["models_url"],
            json!({"type": "text", "value": "https://openrouter.ai/api/v1/models"})
        );
        assert_eq!(change["models"], json!([]));

        let bad_models_url = NewProvider {
            models_url: "http://remote.example.test/models".into(),
            ..form
        };
        assert!(add_provider("r1", &[], &bad_models_url).is_err());
    }

    #[test]
    fn static_model_default_reasoning_effort_and_mandatory_edit_and_validate() {
        let mut snap = registry(json!([{
            "id": "fixture",
            "fields": {},
            "models": [{
                "id": {"type": "text", "value": "r1"},
                "default_reasoning_effort": {"type": "text", "value": "medium"},
                "reasoning_mandatory": {"type": "bool", "value": false}
            }]
        }]));
        snap.lossless_reasoning_levels = true;
        let rows = providers(&snap);
        let model = &rows[0].models[0];
        assert_eq!(
            model.default_reasoning_effort.editable(),
            Some(Some("medium"))
        );
        assert_eq!(model.reasoning_mandatory.editable(), Some(Some(false)));

        let request = edit_static_model(
            "revision-1",
            "fixture",
            model,
            StaticModelDraft {
                default_reasoning_effort: Some("high"),
                reasoning_mandatory: Some(Some(true)),
                ..StaticModelDraft::default()
            },
        )
        .unwrap();
        assert_eq!(
            model_fields(request),
            json!({
                "default_reasoning_effort": {"type": "text", "value": "high"},
                "reasoning_mandatory": {"type": "bool", "value": true}
            })
        );

        let cleared = edit_static_model(
            "revision-1",
            "fixture",
            model,
            StaticModelDraft {
                default_reasoning_effort: Some(""),
                reasoning_mandatory: Some(None),
                ..StaticModelDraft::default()
            },
        )
        .unwrap();
        assert_eq!(
            model_fields(cleared),
            json!({
                "default_reasoning_effort": Value::Null,
                "reasoning_mandatory": Value::Null
            })
        );

        assert!(
            edit_static_model(
                "revision-1",
                "fixture",
                model,
                StaticModelDraft {
                    default_reasoning_effort: Some("invalid-level"),
                    ..StaticModelDraft::default()
                },
            )
            .is_err()
        );
    }

    #[test]
    fn probe_saved_provider_uses_probe_when_url_visible_and_applies_detected_fix() {
        let snap = registry(json!([
            {
                "id": "visible",
                "fields": {
                    "base_url": {"type": "text", "value": "https://api.example.test"},
                    "wire_api": {"type": "text", "value": "responses"},
                    "discovery": {"type": "bool", "value": true}
                },
                "models": []
            },
            {
                "id": "private",
                "fields": {"base_url": {"type": "private"}},
                "models": []
            }
        ]));
        let rows = providers(&snap);
        assert!(rows[0].discovery_enabled());
        assert!(!rows[1].discovery_enabled());
        let probe_req = probe_saved_provider("visible", "revision-1", "revision-1", &rows).unwrap();
        assert_eq!(
            serde_json::to_value(probe_req).unwrap(),
            json!({
                "action": "probe_provider",
                "id": "visible",
                "revision": "revision-1",
                "expected_base_url": "https://api.example.test"
            })
        );
        let fallback_req =
            probe_saved_provider("private", "revision-1", "revision-1", &rows).unwrap();
        assert_eq!(
            serde_json::to_value(fallback_req).unwrap(),
            json!({
                "action": "test_provider",
                "id": "private",
                "revision": "revision-1"
            })
        );

        let detected = ProbeResult {
            matched_saved: false,
            base_url: "https://api.example.test/v1".into(),
            wire_api: "chat_completions".into(),
            models: vec!["m1".into(), "m2".into()],
        };
        match summarize_probe(detected.clone(), true) {
            ProbeSummary::Detected { message, probe } => {
                assert!(message.contains("https://api.example.test/v1"), "{message}");
                assert!(message.contains("2 models"), "{message}");
                assert_eq!(probe, detected);
            }
            ProbeSummary::Matched { .. } => panic!("expected Detected summary"),
        }

        let fix = apply_probe_fix("visible", "revision-1", "revision-1", &rows, &detected).unwrap();
        assert_eq!(
            serde_json::to_value(fix).unwrap()["edit"]["changes"][0]["row"]["fields"],
            json!({
                "base_url": {"type": "text", "value": "https://api.example.test/v1"},
                "wire_api": {"type": "text", "value": "chat_completions"}
            })
        );
        // Stale revision refuses to apply the probe fix.
        assert!(apply_probe_fix("visible", "revision-1", "revision-2", &rows, &detected).is_none());
    }
}
