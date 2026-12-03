use super::{Message, Providers, SaveKind, button, field, hint};
use crate::{
    arcade::{self, Palette, Tone},
    mobile::keyboard,
    preferences::TextSize,
    provider_setup::provider_edit,
};
use gpui::{
    AppContext as _, Context, Entity, Focusable as _, ParentElement as _, Styled as _,
    Subscription, Window, px,
};
use gpui_component::{ActiveTheme as _, Disableable as _, input::InputState};

pub(super) struct Editor {
    target: provider_edit::Target,
    name: Option<Entity<InputState>>,
    base_url: Option<Entity<InputState>>,
    _subscriptions: Vec<Subscription>,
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
        editor.target.current(&self.rows, &self.revision)?;
        // Keep the focused control above the keyboard on a short, large-text
        // form. Done restores the full review and the same input's draft.
        for (label, input) in [
            ("Display name", editor.name.as_ref()),
            ("API endpoint", editor.base_url.as_ref()),
        ] {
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
        if name.is_none() && base_url.is_none() {
            return;
        }
        let subscriptions = name
            .iter()
            .chain(base_url.iter())
            .map(|input| {
                cx.subscribe_in(input, window, |_, _, event, _, cx| {
                    keyboard(event);
                    cx.notify();
                })
            })
            .collect();
        self.provider_editor = Some(Editor {
            target,
            name,
            base_url,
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
        let Some(provider) = editor.target.current(&self.rows, &self.revision) else {
            return;
        };
        let name_changed = provider_edit::name_change(provider, name.as_deref());
        let base_url_changed = provider_edit::base_url_change(provider, base_url.as_deref());
        let Some(request) = editor.target.request(
            &self.rows,
            &self.revision,
            name.as_deref(),
            base_url.as_deref(),
        ) else {
            cx.notify();
            return;
        };
        let origin = self.client.origin();
        let notice = match (name_changed.is_some(), base_url_changed.as_deref()) {
            (true, Some(base_url)) => format!(
                "Saved display name and endpoint for {} on {origin}: {base_url}",
                provider.id
            ),
            (false, Some(base_url)) => {
                format!("Saved endpoint for {} on {origin}: {base_url}", provider.id)
            }
            (true, None) => format!("Saved display name for {} on {origin}.", provider.id),
            (false, None) => return,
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
        let name_changed = provider_edit::name_change(provider, name.as_deref()).is_some();
        let base_url_changed =
            provider_edit::base_url_change(provider, base_url.as_deref()).is_some();
        let name_valid = editor
            .name
            .as_ref()
            .map(|input| !input.read(cx).value().trim().is_empty())
            .unwrap_or(true);
        let base_url_valid = base_url
            .as_deref()
            .is_none_or(provider_edit::valid_base_url);
        let can_save =
            !self.busy && name_valid && base_url_valid && (name_changed || base_url_changed);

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
        view.child(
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
}
