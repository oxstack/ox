use super::{Message, Providers, SaveKind, button, field, hint, wire_label};
use crate::{
    arcade::{self, Palette, Tone},
    mobile::keyboard_for,
    preferences::TextSize,
    provider_setup::{WIRE_CHOICES, adapter, provider_edit},
};
use gpui::{
    AppContext as _, Context, Entity, Focusable as _, ParentElement as _, SharedString,
    Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _, input::InputState, switch::Switch,
};
use gpui_mobile::KeyboardType;
use ox_desk_core::settings_protocol::model::Key;
use std::collections::BTreeMap;

pub(super) struct Editor {
    target: provider_edit::Target,
    name: Option<Entity<InputState>>,
    base_url: Option<Entity<InputState>>,
    wire_api: Option<String>,
    env_key: Option<Entity<InputState>>,
    discovery: Option<bool>,
    models_url: Option<Entity<InputState>>,
    advanced_open: bool,
    advanced_inputs: BTreeMap<Key, Entity<InputState>>,
    advanced_choices: adapter::Draft,
    _subscriptions: Vec<Subscription>,
}

impl Editor {
    fn adapter_draft(&self, cx: &Context<Providers>) -> adapter::Draft {
        let mut draft = self.advanced_choices.clone();
        draft.extend(
            self.advanced_inputs
                .iter()
                .map(|(&key, input)| (key, input.read(cx).value().to_string())),
        );
        draft
    }
}

impl Providers {
    pub(super) fn focused_provider_field(
        &self,
        editor: &Editor,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let narrow_large_text = window.viewport_size().width < px(380.)
            && cx.theme().font_size >= px(TextSize::Largest.base_font_px());
        if !narrow_large_text || !self.registry_readable {
            return None;
        }
        #[cfg(target_os = "ios")]
        let keyboard_visible = gpui_mobile::keyboard_height() > 0.0;
        #[cfg(target_os = "android")]
        let keyboard_visible = crate::android_ime::visible();
        if !keyboard_visible {
            return None;
        }
        let provider = editor.target.current(&self.rows, &self.revision)?;
        // Keep the focused control above the keyboard on a short, large-text
        // form. Done restores the full review and the same input's draft.
        let advanced = provider
            .adapter
            .iter()
            .filter(|_| editor.advanced_open)
            .map(|field| {
                (
                    field.spec.title,
                    editor.advanced_inputs.get(&field.spec.key),
                )
            });
        for (label, input) in [
            ("Display name", editor.name.as_ref()),
            ("API endpoint", editor.base_url.as_ref()),
            ("Key environment variable", editor.env_key.as_ref()),
            ("Model catalog URL", editor.models_url.as_ref()),
        ]
        .into_iter()
        .chain(advanced)
        {
            if let Some(input) = input
                && input.read(cx).focus_handle(cx).is_focused(window)
            {
                return Some(field(label, input, self.busy, cx));
            }
        }
        None
    }

    pub(super) fn begin_edit_provider(
        &mut self,
        target: provider_edit::Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy
            || !self.registry_readable
            || self.provider_editor.is_some()
            || self.model_editor.is_some()
            || self.legacy_editor.is_some()
        {
            return;
        }
        let Some(provider) = target.current(&self.rows, &self.revision) else {
            return;
        };
        let name = provider_edit::visible_name(provider)
            .map(|name| cx.new(|cx| InputState::new(window, cx).default_value(name.to_owned())));
        let base_url = provider_edit::visible_base_url(provider).map(|base_url| {
            cx.new(|cx| InputState::new(window, cx).default_value(base_url.to_owned()))
        });
        let wire_api = provider_edit::editable_wire_api(provider).map(str::to_owned);
        let env_key = provider_edit::editable_env_key(provider).map(|env_key| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("PROVIDER_API_KEY")
                    .default_value(env_key.to_owned())
            })
        });
        let discovery = provider_edit::editable_discovery(provider);
        let models_url = provider_edit::editable_models_url(provider).map(|models_url| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Defaults to provider's /models")
                    .default_value(models_url.to_owned())
            })
        });
        let advanced_inputs: BTreeMap<_, _> = provider
            .adapter
            .iter()
            .filter_map(|field| {
                let adapter::Setting::Editable(value) = &field.setting else {
                    return None;
                };
                if field.spec.kind.choices().is_some() {
                    return None;
                }
                let initial = value.as_ref().map(adapter::as_input).unwrap_or_default();
                let placeholder = if field.spec.kind == adapter::Kind::Date {
                    "YYYY-MM-DD"
                } else {
                    "Provider default"
                };
                Some((
                    field.spec.key,
                    cx.new(|cx| {
                        InputState::new(window, cx)
                            .default_value(initial)
                            .placeholder(placeholder)
                    }),
                ))
            })
            .collect();
        let subscriptions = name
            .iter()
            .chain(env_key.iter())
            .chain(advanced_inputs.values())
            .map(|input| (input, KeyboardType::Default))
            .chain(
                base_url
                    .iter()
                    .chain(models_url.iter())
                    .map(|input| (input, KeyboardType::URL)),
            )
            .map(|(input, kind)| {
                cx.subscribe_in(input, window, move |_, _, event, window, cx| {
                    keyboard_for(kind, event, window, cx);
                    cx.notify();
                })
            })
            .collect();
        self.provider_editor = Some(Editor {
            target,
            name,
            base_url,
            wire_api,
            env_key,
            discovery,
            models_url,
            advanced_open: false,
            advanced_inputs,
            advanced_choices: adapter::Draft::new(),
            _subscriptions: subscriptions,
        });
        self.message = None;
        window.blur(cx);
        cx.notify();
    }

    pub(super) fn discard_stale_provider(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.provider_editor.as_ref().is_some_and(|editor| {
            !self.registry_readable || editor.target.current(&self.rows, &self.revision).is_none()
        }) {
            self.provider_editor = None;
            window.blur(cx);
            self.message = Some(Message::error(
                "Provider settings changed on the host. Open the refreshed provider to edit it.",
            ));
        }
    }

    fn save_provider(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.discard_stale_provider(window, cx);
        let Some(editor) = &self.provider_editor else {
            cx.notify();
            return;
        };
        let name = editor
            .name
            .as_ref()
            .map(|input| input.read(cx).value().to_string());
        let base_url = editor
            .base_url
            .as_ref()
            .map(|input| input.read(cx).value().to_string());
        let env_key = editor
            .env_key
            .as_ref()
            .map(|input| input.read(cx).value().to_string());
        let models_url = editor
            .models_url
            .as_ref()
            .map(|input| input.read(cx).value().to_string());
        let Some(provider) = editor.target.current(&self.rows, &self.revision) else {
            return;
        };
        let base_url_changed = provider_edit::base_url_change(provider, base_url.as_deref());
        let advanced = editor.adapter_draft(cx);
        let request = match editor.target.request_edit(
            &self.rows,
            &self.revision,
            provider_edit::EditDraft {
                name: name.as_deref(),
                base_url: base_url.as_deref(),
                wire_api: editor.wire_api.as_deref(),
                env_key: env_key.as_deref(),
                discovery: editor.discovery,
                models_url: models_url.as_deref(),
                adapter: Some(&advanced),
            },
        ) {
            Ok(Some(request)) => request,
            Ok(None) => {
                cx.notify();
                return;
            }
            Err(error) => {
                self.message = Some(Message::error(error));
                cx.notify();
                return;
            }
        };
        let origin = self.client.origin();
        let notice = match base_url_changed.as_deref() {
            Some(base_url) => {
                format!("Saved settings for {} on {origin}: {base_url}", provider.id)
            }
            None => format!("Saved settings for {} on {origin}.", provider.id),
        };
        self.save_request(request, notice, SaveKind::ProviderEdit, window, cx);
    }

    pub(super) fn provider_edit_form(&self, editor: &Editor, cx: &mut Context<Self>) -> gpui::Div {
        let palette = Palette::get(cx);
        let mut view = arcade::card(palette)
            .child(arcade::section_rule(palette, "EDIT PROVIDER", cx))
            .child(hint(
                format!("{} on {}", editor.target.id, self.client.origin()),
                cx,
            ));
        let Some(provider) = editor.target.current(&self.rows, &self.revision) else {
            return view.child(hint(
                "The provider changed on the host. Refresh the list before editing.",
                cx,
            ));
        };
        let name = editor
            .name
            .as_ref()
            .map(|input| input.read(cx).value().to_string());
        let base_url = editor
            .base_url
            .as_ref()
            .map(|input| input.read(cx).value().to_string());
        let env_key = editor
            .env_key
            .as_ref()
            .map(|input| input.read(cx).value().to_string());
        let models_url = editor
            .models_url
            .as_ref()
            .map(|input| input.read(cx).value().to_string());
        let base_url_changed =
            provider_edit::base_url_change(provider, base_url.as_deref()).is_some();
        let base_url_valid = base_url
            .as_deref()
            .is_none_or(provider_edit::valid_base_url);
        let draft = editor.adapter_draft(cx);
        let edit_preview = editor.target.request_edit(
            &self.rows,
            &self.revision,
            provider_edit::EditDraft {
                name: name.as_deref(),
                base_url: base_url.as_deref(),
                wire_api: editor.wire_api.as_deref(),
                env_key: env_key.as_deref(),
                discovery: editor.discovery,
                models_url: models_url.as_deref(),
                adapter: Some(&draft),
            },
        );
        let can_save = !self.busy && matches!(edit_preview, Ok(Some(_)));

        if let Some(input) = &editor.name {
            view = view.child(field("Display name", input, self.busy, cx));
        } else {
            view = view.child(hint("The display name stays private on the host.", cx));
        }
        if let Some(input) = &editor.base_url {
            let current = provider_edit::visible_base_url(provider).unwrap_or_default();
            view = view
                .child(hint(format!("Current destination: {current}"), cx))
                .child(field("API endpoint", input, self.busy, cx));
            if !base_url_valid {
                view = view.child(hint(
                    "Use HTTPS or loopback HTTP. Omit credentials, a query string and a fragment.",
                    cx,
                ));
            } else if base_url_changed {
                view = view.child(arcade::banner(
                    palette,
                    Tone::Warning,
                    "NEW DESTINATION",
                    "New requests use this address. A saved key stays scoped to the old address. An API key set in the host environment can be sent to the new address.",
                    cx,
                ));
            }
        } else {
            view = view.child(hint("The API endpoint stays private on the host.", cx));
        }
        if let Some(selected_wire) = editor.wire_api.as_deref() {
            let target_id = editor.target.id.clone();
            let revision = editor.target.revision.clone();
            let mut protocols = div().flex().flex_wrap().gap_2();
            for (index, wire) in WIRE_CHOICES.into_iter().enumerate() {
                let target_id = target_id.clone();
                let revision = revision.clone();
                protocols = protocols.child(
                    button(("edit-provider-wire", index), wire_label(wire))
                        .selected(selected_wire == wire)
                        .disabled(self.busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.busy
                                && this.registry_readable
                                && let Some(editor) = this.provider_editor.as_mut()
                                && editor.target.id == target_id
                                && editor.target.revision == revision
                                && revision == this.revision
                            {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                editor.wire_api = Some(wire.to_owned());
                                cx.notify();
                            }
                        })),
                );
            }
            view = view
                .child(arcade::eyebrow(palette, Tone::Muted, "PROTOCOL", cx))
                .child(protocols);
        }
        if let Some(input) = &editor.env_key {
            view = view
                .child(field("Key environment variable", input, self.busy, cx))
                .child(hint(
                    "Variable name such as OPENROUTER_API_KEY, or leave blank if no key is needed.",
                    cx,
                ));
        }
        if let Some(discovery) = editor.discovery {
            let target_id = editor.target.id.clone();
            let revision = editor.target.revision.clone();
            view = view.child(
                div()
                    .flex()
                    .items_center()
                    .min_h(px(arcade::TOUCH_TARGET))
                    .child(
                        Switch::new("edit-provider-discovery")
                            .label("Discover models automatically")
                            .checked(discovery)
                            .disabled(self.busy)
                            .on_change(cx.listener(move |this, on: &bool, _, cx| {
                                if !this.busy
                                    && this.registry_readable
                                    && let Some(editor) = this.provider_editor.as_mut()
                                    && editor.target.id == target_id
                                    && editor.target.revision == revision
                                    && revision == this.revision
                                {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    editor.discovery = Some(*on);
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }
        if let Some(input) = &editor.models_url {
            view = view.child(field("Model catalog URL", input, self.busy, cx));
        }
        let can_expand = !provider.adapter.is_empty();
        view.when(can_expand, |view| {
            view.child(
                button(
                    "provider-advanced",
                    if editor.advanced_open {
                        "Hide advanced settings"
                    } else {
                        "Advanced settings"
                    },
                )
                .w_full()
                .disabled(self.busy)
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(editor) = this.provider_editor.as_mut() {
                        editor.advanced_open = !editor.advanced_open;
                        window.blur(cx);
                        cx.notify();
                    }
                })),
            )
            .when(editor.advanced_open, |view| {
                view.children(
                    provider
                        .adapter
                        .iter()
                        .map(|field| self.adapter_field(editor, field, cx)),
                )
            })
        })
        .when_some(edit_preview.err(), |view, error| {
            view.child(hint(error, cx))
        })
        .child(
            arcade::primary_keycap(
                button(
                    "save-provider",
                    if base_url_changed {
                        "Save endpoint"
                    } else {
                        "Save provider"
                    },
                ),
                palette,
            )
            .w_full()
            .disabled(!can_save)
            .on_click(cx.listener(|this, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                this.save_provider(window, cx);
            })),
        )
        .child(
            button("cancel-provider", "Cancel")
                .w_full()
                .disabled(self.busy)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.provider_editor = None;
                    window.blur(cx);
                    cx.notify();
                })),
        )
    }

    fn adapter_field(
        &self,
        editor: &Editor,
        setting: &adapter::Field,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let spec = setting.spec;
        let status = match &setting.setting {
            adapter::Setting::Private => Some("This value stays private on the host."),
            adapter::Setting::Unsupported => Some("This value is managed on the host."),
            adapter::Setting::OlderHost => Some("Update OX on the host to edit this setting."),
            adapter::Setting::Editable(_) => None,
        };
        if let Some(status) = status {
            return super::column().child(spec.title).child(hint(status, cx));
        }
        if let Some(input) = editor.advanced_inputs.get(&spec.key) {
            return field(spec.title, input, self.busy, cx);
        }
        let adapter::Setting::Editable(original) = &setting.setting else {
            return div();
        };
        let value = editor
            .advanced_choices
            .get(&spec.key)
            .cloned()
            .or_else(|| original.as_ref().map(adapter::as_input))
            .unwrap_or_default();
        let options = spec.kind.choices().unwrap_or_default();
        let choices = std::iter::once(("", "Provider default")).chain(options.iter().copied());
        let target = &editor.target;
        let buttons = choices.map(|(id, caption)| {
            let target_id = target.id.clone();
            let revision = target.revision.clone();
            button(
                SharedString::from(format!("adapter-{}-{id}", spec.key.name())),
                caption,
            )
            .accessibility_label(format!("{}: {caption}", spec.title))
            .selected(value == id)
            .disabled(self.busy)
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.busy
                    && this.registry_readable
                    && let Some(editor) = this.provider_editor.as_mut()
                    && editor.target.id == target_id
                    && editor.target.revision == revision
                    && revision == this.revision
                {
                    editor.advanced_choices.insert(spec.key, id.into());
                    cx.notify();
                }
            }))
        });
        super::column()
            .child(spec.title)
            .child(div().flex().flex_wrap().gap_2().children(buttons))
    }
}
