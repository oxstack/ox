use super::*;
use crate::{keyboard_on_tap, routine_tools};
use gpui::px;
use gpui_component::{
    button::ButtonVariants as _,
    input::{Input, InputState},
};

pub(super) struct EmitForm {
    project: Option<String>,
    source: Field,
    name: Field,
    event_id: Field,
    payload: Entity<TextareaState>,
    _payload_keyboard: Subscription,
}

pub(super) struct WebhookForm {
    project: Option<String>,
    repository: Field,
    secret: Entity<InputState>,
    _secret_keyboard: Subscription,
}

impl Mobile {
    pub(super) fn open_routine_emit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        light_tap();
        let payload = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 6)
                .placeholder(r#"{"severity":"high"}"#)
        });
        let payload_keyboard = cx.subscribe_in(&payload, window, |_, _, event, window, cx| {
            super::super::keyboard(event, window, cx);
            cx.notify();
        });
        self.routines.error = None;
        self.routines.notice = None;
        self.routines.webhook_form = None;
        self.routines.emit_form = Some(EmitForm {
            project: self.routines.project.clone(),
            source: Field::new("workspace-monitor", "", window, cx),
            name: Field::new("memory.high", "", window, cx),
            event_id: Field::new("Auto-generated if blank", "", window, cx),
            payload,
            _payload_keyboard: payload_keyboard,
        });
        self.routines.page = Page::Emit;
        cx.notify();
    }

    pub(super) fn open_routine_webhook(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        light_tap();
        let initial_project = self
            .routines
            .project
            .as_deref()
            .and_then(|id| self.find_project(id))
            .or_else(|| self.defined().first())
            .cloned();
        let repo_seed = initial_project
            .as_ref()
            .map(routine_tools::github_repo_seed)
            .unwrap_or_default();
        let secret = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("GitHub webhook signing secret")
                .masked(true)
        });
        let secret_keyboard = cx.subscribe_in(&secret, window, |_, _, event, window, cx| {
            super::super::keyboard(event, window, cx);
            cx.notify();
        });
        self.routines.error = None;
        self.routines.notice = None;
        self.routines.emit_form = None;
        self.routines.webhook_form = Some(WebhookForm {
            project: initial_project.map(|p| p.id),
            repository: Field::new("OWNER/REPO", &repo_seed, window, cx),
            secret,
            _secret_keyboard: secret_keyboard,
        });
        self.routines.page = Page::Webhook;
        cx.notify();
    }

    fn submit_routine_emit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.routines.emit_form.as_ref() else {
            return;
        };
        let source = form.source.text(cx);
        let name = form.name.text(cx);
        let event_id = form.event_id.text(cx);
        let project = form.project.clone();
        let payload = form.payload.read(cx).value().to_string();
        match routine_tools::build_emit_request(&source, &name, &event_id, project, &payload) {
            Ok(request) => {
                window.blur(cx);
                self.request_routine(request, Outcome::Emit, window, cx);
            }
            Err(error) => {
                self.routines.error = Some(error);
                cx.notify();
            }
        }
    }

    fn submit_routine_webhook_configure(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.routines.webhook_form.as_ref() else {
            return;
        };
        let project = form.project.clone();
        let repository = form.repository.text(cx);
        let secret = form.secret.read(cx).value().to_string();
        match routine_tools::build_github_webhook_configure(
            project.as_deref(),
            &repository,
            &secret,
        ) {
            Ok(request) => {
                window.blur(cx);
                self.request_routine(request, Outcome::WebhookConfigure, window, cx);
            }
            Err(error) => {
                self.routines.error = Some(error);
                cx.notify();
            }
        }
    }

    fn submit_routine_webhook_disable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.routines.webhook_form.as_ref() else {
            return;
        };
        let project = form.project.clone();
        match routine_tools::build_github_webhook_disable(project.as_deref()) {
            Ok(request) => {
                window.blur(cx);
                self.request_routine(request, Outcome::WebhookDisable, window, cx);
            }
            Err(error) => {
                self.routines.error = Some(error);
                cx.notify();
            }
        }
    }

    pub(super) fn routine_emit_screen(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let Some(form) = self.routines.emit_form.as_ref() else {
            return column().child(arcade::card(palette).child(note("Emit form closed.", palette)));
        };
        let busy = self.routines.request.is_some();
        let mut scope_chips = actions().child(
            button("mobile-emit-project-none", "Host-wide")
                .selected(form.project.is_none())
                .toggled(form.project.is_none())
                .disabled(busy)
                .on_click(cx.listener(|app, _, _, cx| {
                    if let Some(form) = app.routines.emit_form.as_mut() {
                        light_tap();
                        form.project = None;
                        cx.notify();
                    }
                })),
        );
        for (index, project) in self.defined().iter().enumerate() {
            let id = project.id.clone();
            let chosen = form.project.as_deref() == Some(id.as_str());
            scope_chips = scope_chips.child(
                button(("mobile-emit-project", index), project.name.clone())
                    .selected(chosen)
                    .toggled(chosen)
                    .disabled(busy)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if let Some(form) = app.routines.emit_form.as_mut() {
                            light_tap();
                            form.project = Some(id.clone());
                            cx.notify();
                        }
                    })),
            );
        }
        column().child(
            arcade::card(palette)
                .child(arcade::eyebrow(palette, Tone::Accent, "EMIT EVENT", cx))
                .child(note(
                    "Publish a custom event to trigger matching routines on this host.",
                    palette,
                ))
                .child(label("Project scope"))
                .child(scope_chips)
                .child(label("Event source"))
                .child(form.source.view(cx))
                .child(label("Event name"))
                .child(form.name.view(cx))
                .child(label("Event ID (optional)"))
                .child(form.event_id.view(cx))
                .child(label("JSON payload (optional)"))
                .child(keyboard_on_tap(
                    Textarea::new(&form.payload).disabled(busy),
                    form.payload.read(cx).focus_handle(cx),
                ))
                .child(
                    actions()
                        .child(
                            arcade::primary_keycap(
                                button(
                                    "mobile-emit-submit",
                                    if busy { "Emitting…" } else { "Emit event" },
                                ),
                                palette,
                            )
                            .flex_1()
                            .disabled(busy)
                            .on_click(cx.listener(
                                |app, _, window, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                                    app.submit_routine_emit(window, cx);
                                },
                            )),
                        )
                        .child(
                            button("mobile-emit-close", "Close")
                                .disabled(busy)
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.routines_back(window, cx);
                                })),
                        ),
                ),
        )
    }

    pub(super) fn routine_webhook_screen(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let Some(form) = self.routines.webhook_form.as_ref() else {
            return column()
                .child(arcade::card(palette).child(note("Webhook form closed.", palette)));
        };
        let busy = self.routines.request.is_some();
        let projects = self.defined();
        let mut project_chips = actions();
        for (index, project) in projects.iter().enumerate() {
            let id = project.id.clone();
            let repo_seed = routine_tools::github_repo_seed(project);
            let chosen = form.project.as_deref() == Some(id.as_str());
            project_chips = project_chips.child(
                button(("mobile-webhook-project", index), project.name.clone())
                    .selected(chosen)
                    .toggled(chosen)
                    .disabled(busy)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if let Some(form) = app.routines.webhook_form.as_mut() {
                            light_tap();
                            form.project = Some(id.clone());
                            if !repo_seed.is_empty() {
                                form.repository.set(repo_seed.clone(), window, cx);
                            }
                            cx.notify();
                        }
                    })),
            );
        }
        let mut card = arcade::card(palette)
            .child(arcade::eyebrow(palette, Tone::Accent, "GITHUB WEBHOOK", cx))
            .child(note(
                "Bind a registered project to a GitHub repository and signing secret.",
                palette,
            ));
        if projects.is_empty() {
            card = card
                .child(note(
                    "Register a project on this host before configuring a GitHub webhook.",
                    palette,
                ))
                .child(
                    button("mobile-webhook-empty-close", "Close").on_click(cx.listener(
                        |app, _, window, cx| {
                            app.routines_back(window, cx);
                        },
                    )),
                );
            return column().child(card);
        }
        card = card
            .child(label("Registered project"))
            .child(project_chips)
            .child(label("GitHub repository (OWNER/REPO)"))
            .child(form.repository.view(cx))
            .child(label("Signing secret"))
            .child(keyboard_on_tap(
                Input::new(&form.secret)
                    .min_h(px(arcade::TOUCH_TARGET))
                    .disabled(busy),
                form.secret.read(cx).focus_handle(cx),
            ))
            .child(
                actions()
                    .child(
                        arcade::primary_keycap(
                            button(
                                "mobile-webhook-save",
                                if busy { "Saving…" } else { "Save webhook" },
                            ),
                            palette,
                        )
                        .flex_1()
                        .disabled(busy)
                        .on_click(cx.listener(|app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                            app.submit_routine_webhook_configure(window, cx);
                        })),
                    )
                    .child(
                        button("mobile-webhook-disable", "Disable")
                            .danger()
                            .disabled(busy || form.project.is_none())
                            .on_click(cx.listener(|app, _, window, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
                                app.submit_routine_webhook_disable(window, cx);
                            })),
                    )
                    .child(
                        button("mobile-webhook-close", "Close")
                            .disabled(busy)
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.routines_back(window, cx);
                            })),
                    ),
            );
        column().child(card)
    }
}
