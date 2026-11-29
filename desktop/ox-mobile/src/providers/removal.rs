use super::{ProviderView, Providers, SaveKind, button, column, hint};
use crate::provider_setup::ProviderRemoval;
use gpui::{Context, FontWeight, ParentElement as _, Styled as _, Window, div};
use gpui_component::{
    ActiveTheme as _, Disableable as _,
    button::{Button, ButtonVariants as _},
};

impl Providers {
    pub(super) fn reviewed_provider_removal(&self) -> Option<&ProviderView> {
        self.provider_removal
            .as_ref()?
            .current(&self.rows, &self.revision)
            .filter(|_| self.registry_readable)
    }

    fn begin_provider_removal(
        &mut self,
        target: ProviderRemoval,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy
            || !self.registry_readable
            || self.provider_removal.is_some()
            || self.model_editor.is_some()
            || self.provider_editor.is_some()
            || self.legacy_editor.is_some()
            || target.current(&self.rows, &self.revision).is_none()
        {
            return;
        }
        self.provider_removal = Some(target);
        self.message = None;
        window.blur(cx);
        cx.notify();
    }

    fn confirm_provider_removal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.reviewed_provider_removal().is_none() {
            return;
        }
        let Some(target) = self.provider_removal.take() else {
            return;
        };
        let Some(request) = target.request(&self.rows, &self.revision) else {
            return;
        };
        self.save_request(
            request,
            format!("Removed provider {} from this host.", target.id),
            SaveKind::RemoveProvider,
            window,
            cx,
        );
    }

    pub(super) fn remove_provider_button(
        &self,
        provider: &ProviderView,
        cx: &mut Context<Self>,
    ) -> Button {
        let id = provider.id.clone();
        let revision = self.revision.clone();
        button(format!("review-remove-provider-{id}"), "Remove provider…")
            .accessibility_label(format!("Remove provider {id}"))
            .disabled(self.busy || revision.is_empty())
            .on_click(cx.listener(move |view, _, window, cx| {
                view.begin_provider_removal(
                    ProviderRemoval {
                        id: id.clone(),
                        revision: revision.clone(),
                    },
                    window,
                    cx,
                );
            }))
    }

    pub(super) fn provider_removal_form(
        &self,
        provider: &ProviderView,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let display_name = provider
            .name
            .as_ref()
            .filter(|name| *name != &provider.id)
            .map(|name| hint(name.clone(), cx));
        column()
            .p_2()
            .rounded_md()
            .bg(cx.theme().secondary)
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Remove provider?"))
            .children(display_name)
            .child(hint(format!("Provider ID: {}", provider.id), cx))
            .child(hint(
                "This removes the provider configuration and its static model entries from this host.",
                cx,
            ))
            .child(
                button("confirm-remove-provider", "Remove provider")
                    .danger()
                    .disabled(self.busy)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.confirm_provider_removal(window, cx);
                    })),
            )
            .child(
                button("cancel-remove-provider", "Keep provider")
                    .disabled(self.busy)
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.provider_removal = None;
                        cx.notify();
                    })),
            )
    }
}
