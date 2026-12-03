use super::{Message, Providers, SaveKind, button, field, hint, wire_label};
use crate::{
    arcade::{self, Palette},
    mobile::keyboard,
    provider_setup::display_name,
};
use gpui::{
    AppContext as _, Context, Entity, ParentElement as _, Styled as _, Subscription, Window,
};
use gpui_component::{Disableable as _, input::InputState};

pub(super) struct Editor {
    target: display_name::Target,
    name: Entity<InputState>,
    _input: Subscription,
}

impl Providers {
    pub(super) fn begin_edit_provider_name(
        &mut self,
        target: display_name::Target,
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
        let Some(name) = target
            .current(&self.rows, &self.revision)
            .and_then(display_name::visible_name)
        else {
            return;
        };
        let name = cx.new(|cx| InputState::new(window, cx).default_value(name.to_owned()));
        let input = cx.subscribe_in(&name, window, |_, _, event, _, cx| {
            keyboard(event);
            cx.notify();
        });
        self.provider_editor = Some(Editor {
            target,
            name,
            _input: input,
        });
        self.message = None;
        window.blur(cx);
        cx.notify();
    }

    pub(super) fn discard_stale_provider_name(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.provider_editor.as_ref().is_some_and(|editor| {
            !self.registry_readable || editor.target.current(&self.rows, &self.revision).is_none()
        }) {
            self.provider_editor = None;
            window.blur(cx);
            self.message = Some(Message::error(
                "Provider settings changed on the host. Open the refreshed provider to edit its name.",
            ));
        }
    }

    fn save_provider_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.discard_stale_provider_name(window, cx);
        let Some(editor) = &self.provider_editor else {
            cx.notify();
            return;
        };
        let input = editor.name.read(cx).value();
        if let Some(request) = editor
            .target
            .request(&self.rows, &self.revision, input.as_ref())
        {
            self.save_request(
                request,
                "Provider name saved.".into(),
                SaveKind::ProviderName,
                window,
                cx,
            );
        }
    }

    pub(super) fn provider_name_form(&self, editor: &Editor, cx: &mut Context<Self>) -> gpui::Div {
        let palette = Palette::get(cx);
        let mut view = arcade::card(palette)
            .child(arcade::section_rule(palette, "EDIT PROVIDER", cx))
            .child(hint(format!("ID: {}", editor.target.id), cx));
        if let Some(provider) = editor.target.current(&self.rows, &self.revision) {
            let endpoint = provider
                .base_url
                .as_deref()
                .unwrap_or("Retained on the host");
            let protocol = provider
                .wire_api
                .as_deref()
                .map(wire_label)
                .unwrap_or("Host setting");
            let input = editor.name.read(cx).value();
            let name = input.trim();
            let can_save = !name.is_empty()
                && display_name::visible_name(provider).is_some_and(|before| before.trim() != name);
            view = view
                .child(hint(format!("Endpoint: {endpoint}"), cx))
                .child(hint(format!("Protocol: {protocol}"), cx))
                .child(field(
                    "Display name (required)",
                    &editor.name,
                    self.busy,
                    cx,
                ))
                .child(hint("Use the provider ID to reset the label.", cx))
                .child(
                    arcade::primary_keycap(
                        button("save-provider-name", "Save name").w_full(),
                        palette,
                    )
                    .disabled(self.busy || !can_save)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.save_provider_name(window, cx)),
                    ),
                );
        }
        view.child(
            button("cancel-provider-name", "Cancel")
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
