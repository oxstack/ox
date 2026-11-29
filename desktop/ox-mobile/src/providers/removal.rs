use super::{ProviderView, Providers, SaveKind, button, column, hint};
use crate::provider_setup::ProviderRemoval;
use gpui::{Context, ParentElement as _, Window};
use gpui_component::{Disableable as _, button::ButtonVariants as _};

impl Providers {
    fn remove_provider(
        &mut self,
        target: &ProviderRemoval,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy
            || !self.registry_readable
            || self.model_editor.is_some()
            || self.provider_editor.is_some()
            || self.legacy_editor.is_some()
        {
            return;
        }
        let Some(request) = target.request(&self.rows, &self.revision) else {
            return;
        };
        window.blur(cx);
        self.save_request(
            request,
            format!("Removed provider {} from this host.", target.id),
            SaveKind::RemoveProvider,
            window,
            cx,
        );
    }

    pub(super) fn remove_provider_action(
        &self,
        provider: &ProviderView,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let id = &provider.id;
        let target = ProviderRemoval {
            id: id.clone(),
            revision: self.revision.clone(),
        };
        column()
            .child(hint(
                format!("Removes {id} and its static model entries from this host."),
                cx,
            ))
            .child(
                button(format!("remove-provider-{id}"), "Remove provider")
                    .danger()
                    .accessibility_label(format!(
                        "Remove provider {id} and its static model entries"
                    ))
                    .disabled(self.busy || target.revision.is_empty())
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.remove_provider(&target, window, cx);
                    })),
            )
    }
}
