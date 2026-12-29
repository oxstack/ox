use super::{Message, Providers, button, field, hint};
use crate::arcade::{self, Palette};
use crate::mobile::keyboard;
use gpui::{
    AppContext as _, Context, Entity, ParentElement as _, Styled as _, Subscription, Window,
};
use gpui_component::{Disableable as _, input::InputState};
use ox_desk_core::settings_protocol::{
    Request,
    model::{Cell, Changes, Edit, Key, Legacy},
};

const FIELDS: [(Key, &str); 5] = [
    (Key::Name, "Display name"),
    (Key::Model, "Model ID"),
    (Key::BaseUrl, "API endpoint"),
    (Key::ModelCatalogUrl, "Model catalog URL"),
    (Key::CredentialEnv, "Key environment variable"),
];

pub(super) struct Editor {
    pub(super) id: String,
    pub(super) revision: String,
    fields: Vec<Field>,
    _subscriptions: Vec<Subscription>,
}

struct Field {
    key: Key,
    label: &'static str,
    original: String,
    input: Entity<InputState>,
}

impl Editor {
    fn new(
        legacy: &Legacy,
        revision: &str,
        window: &mut Window,
        cx: &mut Context<Providers>,
    ) -> Self {
        let fields: Vec<_> = FIELDS
            .into_iter()
            .filter_map(|(key, label)| {
                let original = match if key == Key::Model {
                    legacy.model.as_ref()
                } else {
                    legacy.fields.get(&key)
                } {
                    Some(Cell::Text(value)) => value.clone(),
                    None => String::new(),
                    // Redacted values do not participate in an edit.
                    Some(_) => return None,
                };
                let input = cx.new(|cx| InputState::new(window, cx));
                input.update(cx, |field, cx| {
                    field.set_value(original.clone(), window, cx)
                });
                Some(Field {
                    key,
                    label,
                    original,
                    input,
                })
            })
            .collect();
        let subscriptions = fields
            .iter()
            .map(|row| {
                cx.subscribe_in(&row.input, window, |_, _, event, window, cx| {
                    keyboard(event, window, cx);
                    cx.notify();
                })
            })
            .collect();
        Self {
            id: legacy.id.clone(),
            revision: revision.to_owned(),
            fields,
            _subscriptions: subscriptions,
        }
    }

    fn changes(&self, cx: &Context<Providers>) -> Changes {
        self.fields
            .iter()
            .filter_map(|field| {
                let input = field.input.read(cx).value();
                let input = input.trim();
                (input != field.original.trim()).then(|| {
                    let value = (!input.is_empty()).then(|| Cell::Text(input.to_owned()));
                    (field.key, value)
                })
            })
            .collect()
    }
}

impl Providers {
    pub(super) fn begin_edit_legacy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((legacy, revision)) = self
            .legacy
            .as_ref()
            .filter(|_| !self.busy && self.provider_editor.is_none())
        else {
            return;
        };
        self.legacy_editor = Some(Editor::new(legacy, revision, window, cx));
        self.message = None;
        window.blur(cx);
        cx.notify();
    }

    pub(super) fn save_legacy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.legacy_editor.as_ref().filter(|_| !self.busy) else {
            return;
        };
        if !self.legacy_is_current(editor) {
            self.message = Some(Message::error(
                "Legacy settings changed. Close this form and open it again.",
            ));
            cx.notify();
            return;
        }
        let fields = editor.changes(cx);
        if fields.is_empty() {
            return;
        }
        self.save_request(
            Request::Edit {
                revision: editor.revision.clone(),
                edit: Edit::Legacy {
                    id: editor.id.clone(),
                    fields,
                },
            },
            "Legacy Codex settings saved.".into(),
            super::SaveKind::Legacy,
            window,
            cx,
        );
    }

    fn legacy_is_current(&self, editor: &Editor) -> bool {
        self.legacy.as_ref().is_some_and(|(legacy, revision)| {
            legacy.id == editor.id && *revision == editor.revision
        })
    }

    pub(super) fn legacy_form(&self, editor: &Editor, cx: &mut Context<Self>) -> gpui::Div {
        let current = self.legacy_is_current(editor);
        let disabled = self.busy || !current;
        let palette = Palette::get(cx);
        let mut view = arcade::card(palette)
            .child(arcade::section_rule(palette, "LEGACY CODEX SETTINGS", cx))
            .child(hint(format!("Provider · {}", editor.id), cx));
        for row in &editor.fields {
            view = view.child(field(row.label, &row.input, disabled, cx));
        }
        if editor.fields.len() != FIELDS.len() {
            view = view.child(hint("Private fields stay on the host.", cx));
        }
        if !current {
            view = view.child(hint(
                "Close this form and open it again to review the refreshed settings.",
                cx,
            ));
        }
        view.child(
            arcade::primary_keycap(
                button(
                    "save-legacy",
                    if self.busy {
                        "Saving…"
                    } else {
                        "Save changes"
                    },
                )
                .w_full(),
                palette,
            )
            .disabled(disabled || editor.changes(cx).is_empty())
            .on_click(cx.listener(|this, _, window, cx| this.save_legacy(window, cx))),
        )
        .child(
            button("close-legacy", "Close")
                .w_full()
                .disabled(self.busy)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.legacy_editor = None;
                    window.blur(cx);
                    cx.notify();
                })),
        )
    }
}
