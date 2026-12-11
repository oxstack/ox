use super::{Draft, Reload};
use crate::{
    arcade::{self, Palette, Tone},
    keyboard_on_tap,
    mobile::{button, column, keyboard, scroll},
};
use gpui::{
    AppContext as _, Context, Entity, Focusable as _, FontWeight, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _, rgb,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _,
    input::{InputEvent, Textarea, TextareaState},
};
use ox_desk_core::settings_protocol::{Document, Request, model::Outcome};
use ox_host_web::client::{self, PairedClient};
use std::io;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Work {
    Load,
    Save,
}

struct Editor {
    draft: Draft,
    text: Entity<TextareaState>,
    _text_events: Subscription,
}

pub(crate) struct AdvancedConfiguration {
    client: PairedClient,
    documents: Option<Vec<Document>>,
    editor: Option<Editor>,
    pending: Option<Work>,
    notice: Option<(bool, String)>,
    _request: Option<Task<()>>,
}

impl AdvancedConfiguration {
    pub(crate) fn new(client: PairedClient, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            client,
            documents: None,
            editor: None,
            pending: None,
            notice: None,
            _request: None,
        };
        view.load(window, cx);
        view
    }

    pub(crate) fn editing(&self) -> bool {
        self.editor.is_some()
    }

    fn open(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending.is_some() || self.editor.is_some() {
            return;
        }
        let Some(document) = self
            .documents
            .as_ref()
            .and_then(|documents| documents.iter().find(|document| document.id == id))
            .cloned()
        else {
            return;
        };
        let text = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(10)
                .default_value(document.text.clone())
        });
        let text_events = cx.subscribe_in(&text, window, |view, _, event, window, cx| {
            let editable = view.pending.is_none()
                && view
                    .editor
                    .as_ref()
                    .is_some_and(|editor| editor.draft.reload.is_none());
            if editable || matches!(event, InputEvent::Blur) {
                keyboard(event, window, cx);
            }
            if matches!(event, InputEvent::Change) {
                if editable {
                    view.notice = None;
                }
                cx.notify();
            }
        });
        self.editor = Some(Editor {
            draft: Draft::new(document),
            text,
            _text_events: text_events,
        });
        cx.notify();
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request(Work::Load, Request::ReadAdvanced, window, cx);
    }

    fn save(&mut self, id: gpui::EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self
            .editor
            .as_ref()
            .filter(|editor| self.pending.is_none() && editor.text.entity_id() == id)
        else {
            return;
        };
        let Some(request) = editor.draft.request(&editor.text.read(cx).value()) else {
            return;
        };
        self.notice = None;
        window.blur(cx);
        self.request(Work::Save, request, window, cx);
    }

    fn leave_editor(&mut self, id: gpui::EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self
            .editor
            .as_ref()
            .filter(|editor| self.pending.is_none() && editor.text.entity_id() == id)
        else {
            return;
        };
        let needs_reload = editor.draft.reload.is_some();
        self.editor = None;
        self.notice = None;
        window.blur(cx);
        if needs_reload {
            self.documents = None;
            self.load(window, cx);
        }
        cx.notify();
    }

    fn request(
        &mut self,
        work: Work,
        request: Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending.is_some() {
            return;
        }
        self.pending = Some(work);
        let client = self.client.clone();
        let task = cx.background_spawn(async move {
            let runtime = client::runtime()?;
            let request = serde_json::to_value(request).map_err(io::Error::other)?;
            runtime.block_on(client.settings(request))
        });
        self._request = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.pending = None;
                if let Err(error) = result.and_then(|reply| view.apply(work, reply, window, cx)) {
                    // A legacy provider can disappear before the host can
                    // return a revision. The gateway reports that case using
                    // its fixed, sanitized reload message.
                    let message = error.to_string();
                    let lower = message.to_lowercase();
                    if work == Work::Save && (lower.contains("changed") || lower.contains("reload"))
                    {
                        view.conflict();
                    } else {
                        view.notice = Some((false, message));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn apply(
        &mut self,
        work: Work,
        reply: serde_json::Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> io::Result<()> {
        let unsupported =
            |_| io::Error::other("The host returned an unsupported settings response.");
        match work {
            Work::Load => {
                let documents = serde_json::from_value(reply).map_err(unsupported)?;
                let previous = self.editor.take().map(|editor| editor.draft.document.id);
                self.documents = Some(documents);
                if let Some(id) = previous {
                    self.open(&id, window, cx);
                }
            }
            Work::Save => match serde_json::from_value(reply).map_err(unsupported)? {
                Outcome::Applied => {
                    // The host may rewrite formatting or merge its private
                    // fields. Only a fresh projection can become the next base.
                    if let Some(editor) = &mut self.editor {
                        editor.draft.require_reload(Reload::Saved);
                    }
                    self.notice = Some((true, "Configuration saved on the host.".into()));
                    self.load(window, cx);
                }
                Outcome::ChangedOnDisk { .. } => self.conflict(),
            },
        }
        Ok(())
    }

    fn conflict(&mut self) {
        if let Some(editor) = &mut self.editor {
            editor.draft.require_reload(Reload::Conflict);
        }
        self.notice = Some((
            false,
            "This document changed on the host. Discard your draft and reload before saving again."
                .into(),
        ));
    }
}

impl Render for AdvancedConfiguration {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::get(cx);
        let busy = self.pending.is_some();
        let status = self.notice.as_ref().map(|(success, text)| {
            arcade::banner_dismiss(
                p,
                if *success { Tone::Success } else { Tone::Error },
                if *success { "SAVED" } else { "CONFIG ERROR" },
                text.clone(),
                "dismiss-advanced-config-notice",
                cx.listener(|view, _, _, cx| {
                    view.notice = None;
                    cx.notify();
                }),
                cx,
            )
        });
        if let Some(editor) = &self.editor {
            let document = &editor.draft.document;
            let edited = editor.text.read(cx).value().as_ref() != document.text;
            let reload = editor.draft.reload;
            let input_id = editor.text.entity_id();
            let focus = editor.text.read(cx).focus_handle(cx);
            let input = Textarea::new(&editor.text)
                .font_family(cx.theme().mono_font_family.clone())
                .aria_label(document.title.clone())
                .accessibility_id("advanced-configuration-document")
                .disabled(busy)
                .readonly(reload.is_some());
            let input = if reload.is_some() {
                input.into_any_element()
            } else {
                keyboard_on_tap(input, focus).into_any_element()
            };
            let badge = match reload {
                Some(Reload::Conflict) => Some((Tone::Error, "CONFLICT")),
                Some(Reload::Saved) => Some((Tone::Success, "SAVED")),
                None if edited => Some((Tone::Warning, "EDITED")),
                None => None,
            };
            let body = scroll("advanced-document")
                .child(arcade::section_rule(p, "CONFIGURATION DOCUMENT", cx))
                .child(
                    arcade::card(p)
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(p.fg))
                                        .child(document.title.clone()),
                                )
                                .when_some(badge, |row, (tone, label)| {
                                    row.child(arcade::status_pill(p, tone, label, cx))
                                }),
                        )
                        .child(input),
                );
            return column()
                .flex_1()
                .child(body)
                .children(status)
                .when_some(reload, |view, reason| {
                    let label = match (busy, reason) {
                        (true, _) => "Reloading…",
                        (false, Reload::Conflict) => "Discard draft and reload",
                        (false, Reload::Saved) => "Reload from host",
                    };
                    view.child(
                        arcade::primary_keycap(button("reload-advanced-document", label), p)
                            .disabled(busy)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                if view
                                    .editor
                                    .as_ref()
                                    .is_some_and(|editor| editor.text.entity_id() == input_id)
                                {
                                    view.notice = None;
                                    window.blur(cx);
                                    view.load(window, cx);
                                }
                            })),
                    )
                })
                .when(reload.is_none(), |view| {
                    view.child(
                        arcade::primary_keycap(
                            button(
                                "save-advanced-document",
                                if busy {
                                    "Saving…"
                                } else {
                                    "Save configuration"
                                },
                            ),
                            p,
                        )
                        .disabled(busy || !edited)
                        .on_click(
                            cx.listener(move |view, _, window, cx| view.save(input_id, window, cx)),
                        ),
                    )
                })
                .child(
                    button(
                        "close-advanced-document",
                        if edited && reload != Some(Reload::Saved) {
                            "Discard draft"
                        } else {
                            "Back to documents"
                        },
                    )
                    .disabled(busy)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.leave_editor(input_id, window, cx)
                    })),
                );
        }
        let body = scroll("advanced-documents")
            .children(status)
            .when(busy, |body| {
                body.child(arcade::banner(
                    p,
                    Tone::Accent,
                    "LOADING",
                    "Loading configuration…",
                    cx,
                ))
            })
            .when_some(self.documents.as_ref(), |body, documents| {
                body.when(documents.is_empty(), |body| {
                    body.child(arcade::banner(
                        p,
                        Tone::Muted,
                        "NO DOCUMENTS",
                        "The host has no editable configuration documents.",
                        cx,
                    ))
                })
                .when(!documents.is_empty(), |body| {
                    body.child(arcade::section_rule(p, "HOST DOCUMENTS", cx))
                        .child(arcade::card(p).children(documents.iter().enumerate().map(
                            |(index, document)| {
                                let id = document.id.clone();
                                button(("open-advanced-document", index), document.title.clone())
                                    .w_full()
                                    .disabled(busy)
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.notice = None;
                                        view.open(&id, window, cx);
                                    }))
                            },
                        )))
                })
            })
            .when(!busy && self.documents.is_none(), |body| {
                body.child(
                    arcade::primary_keycap(
                        button("load-advanced-documents", "Reload from host"),
                        p,
                    )
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.notice = None;
                        view.load(window, cx);
                    })),
                )
            });
        column().flex_1().child(body)
    }
}
