use super::Draft;
use crate::{
    arcade::{self, Palette, Tone},
    keyboard_on_tap,
    mobile::{button, column, keyboard, scroll},
};
use gpui::{
    AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _,
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
};
use ox_desk_core::settings_protocol::{
    Request,
    model::{Outcome, Snapshot},
};
use ox_host_web::client::{self, PairedClient};
use std::io;

const CATALOG_PAGE: usize = 40;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Job {
    Load,
    Discover,
    Save,
}

#[derive(Clone, Copy)]
enum OrderEdit {
    Move(usize),
    Remove,
}

pub(crate) struct StarredModels {
    client: PairedClient,
    draft: Option<Draft>,
    search: Entity<InputState>,
    catalog_limit: usize,
    pending: Option<Job>,
    notice: Option<(bool, String)>,
    _subscription: Subscription,
    _request: Option<Task<()>>,
}

impl StarredModels {
    pub(crate) fn new(client: PairedClient, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search or enter alias"));
        let subscription = cx.subscribe_in(&search, window, |this, _, event, window, cx| {
            keyboard(event, window, cx);
            match event {
                InputEvent::Change => {
                    this.catalog_limit = CATALOG_PAGE;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.add_typed(window, cx),
                _ => (),
            }
        });
        let mut view = Self {
            client,
            draft: None,
            search,
            catalog_limit: CATALOG_PAGE,
            pending: None,
            notice: None,
            _subscription: subscription,
            _request: None,
        };
        view.request(Job::Load, Request::ReadRows, window, cx);
        view
    }

    fn request(&mut self, job: Job, request: Request, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending.is_some() {
            return;
        }
        self.pending = Some(job);
        let client = self.client.clone();
        let task = cx.background_spawn(async move {
            let runtime = client::runtime()?;
            let request = serde_json::to_value(request).map_err(io::Error::other)?;
            runtime.block_on(client.settings(request))
        });
        self._request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.pending = None;
                if let Err(error) = result.and_then(|reply| this.apply(job, reply, window, cx)) {
                    this.notice = Some((false, error.to_string()));
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn apply(
        &mut self,
        job: Job,
        reply: serde_json::Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> io::Result<()> {
        let unsupported =
            |_| io::Error::other("The host returned an unsupported settings response.");
        match job {
            Job::Load => {
                let snapshot: Snapshot = serde_json::from_value(reply).map_err(unsupported)?;
                if !snapshot.issues.is_empty() {
                    self.notice = Some((false, snapshot.issues.join(" ")));
                }
                self.draft = Some(Draft::from_snapshot(snapshot));
            }
            Job::Discover => {
                let aliases: Vec<String> = serde_json::from_value(reply).map_err(unsupported)?;
                if let Some(draft) = &mut self.draft {
                    draft.extend_catalog(aliases);
                }
            }
            Job::Save => {
                let outcome: Outcome = serde_json::from_value(reply).map_err(unsupported)?;
                if let Some(draft) = &mut self.draft {
                    draft.invalidate();
                }
                match outcome {
                    Outcome::Applied => {
                        self.notice = Some((true, "Starred models saved.".into()));
                        self.request(Job::Load, Request::ReadRows, window, cx);
                    }
                    Outcome::ChangedOnDisk { .. } => {
                        self.notice = Some((
                            false,
                            "Starred models changed on the host. Reload before editing again."
                                .into(),
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    fn editable(&mut self) -> Option<&mut Draft> {
        self.draft
            .as_mut()
            .filter(|draft| self.pending.is_none() && draft.revision.is_some())
    }

    fn add_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let alias = self.search.read(cx).value().to_string();
        let Some(draft) = self.editable() else { return };
        if alias.trim().is_empty() {
            return;
        }
        draft.add(&alias);
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    fn edit_order(&mut self, index: usize, alias: &str, edit: OrderEdit, cx: &mut Context<Self>) {
        let Some(draft) = self.editable() else { return };
        if draft
            .ordered
            .get(index)
            .is_none_or(|current| current != alias)
        {
            return;
        }
        match edit {
            OrderEdit::Move(other) if other < draft.ordered.len() => {
                draft.ordered.swap(index, other)
            }
            OrderEdit::Move(_) => return,
            OrderEdit::Remove => {
                draft.ordered.remove(index);
            }
        }
        cx.notify();
    }

    fn order_button(
        alias: &str,
        index: usize,
        label: &'static str,
        edit: Option<OrderEdit>,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        let alias = alias.to_owned();
        let is_remove = matches!(edit, Some(OrderEdit::Remove));
        let mut control = button((label, index), label)
            .accessibility_label(match label {
                "Up" => format!("Move {alias} up"),
                "Down" => format!("Move {alias} down"),
                _ => format!("Remove {alias}"),
            })
            .disabled(disabled || edit.is_none())
            .on_click(cx.listener(move |view, _, _, cx| {
                if let Some(edit) = edit {
                    arcade::haptics::trigger(if matches!(edit, OrderEdit::Remove) {
                        arcade::haptics::Haptic::Warning
                    } else {
                        arcade::haptics::Haptic::Light
                    });
                    view.edit_order(index, &alias, edit, cx);
                }
            }));
        if is_remove {
            control = control.danger();
        }
        control
    }
}

impl Render for StarredModels {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let busy = self.pending.is_some();
        let loaded = self.draft.as_ref();
        let can_edit = !busy && loaded.is_some_and(|draft| draft.revision.is_some());
        let status = self.notice.as_ref().map(|(success, text)| {
            arcade::banner_dismiss(
                palette,
                if *success { Tone::Success } else { Tone::Error },
                if *success { "SAVED" } else { "ERROR" },
                text.clone(),
                "dismiss-starred-models-notice",
                cx.listener(|view, _, _, cx| {
                    view.notice = None;
                    cx.notify();
                }),
                cx,
            )
        });
        let mut body = scroll("starred-models")
            .child(arcade::section_rule(palette, "STARRED MODELS", cx))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .child("Starred models appear first in model pickers on this host."),
            );
        let mut footer = column().children(status);

        if let Some(draft) = loaded {
            body = body
                .when(draft.ordered.is_empty(), |body| {
                    body.child(
                        arcade::card(palette).child(
                            div()
                                .text_sm()
                                .text_color(rgb(palette.muted))
                                .child("No starred models."),
                        ),
                    )
                })
                .children(draft.ordered.iter().enumerate().map(|(index, alias)| {
                    arcade::card(palette)
                        .child(
                            div()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .whitespace_normal()
                                .child(alias.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(Self::order_button(
                                    alias,
                                    index,
                                    "Up",
                                    index.checked_sub(1).map(OrderEdit::Move),
                                    !can_edit,
                                    cx,
                                ))
                                .child(Self::order_button(
                                    alias,
                                    index,
                                    "Down",
                                    (index + 1 < draft.ordered.len())
                                        .then_some(OrderEdit::Move(index + 1)),
                                    !can_edit,
                                    cx,
                                ))
                                .child(Self::order_button(
                                    alias,
                                    index,
                                    "Remove",
                                    Some(OrderEdit::Remove),
                                    !can_edit,
                                    cx,
                                )),
                        )
                }));
        }
        if let Some(draft) = loaded.filter(|draft| draft.revision.is_some()) {
            let query = self.search.read(cx).value();
            let focus = self.search.read(cx).focus_handle(cx);
            let mut results = draft
                .available(&query)
                .take(self.catalog_limit + 1)
                .peekable();
            let empty = results.peek().is_none();
            let shown = results.by_ref().take(self.catalog_limit).enumerate();
            body = body
                .child(arcade::section_rule(palette, "AVAILABLE MODELS", cx))
                .child(keyboard_on_tap(
                    Input::new(&self.search)
                        .min_h(px(arcade::TOUCH_TARGET))
                        .disabled(!can_edit),
                    focus,
                ))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            button("add-typed-alias", "Add this alias")
                                .disabled(!can_edit || query.trim().is_empty())
                                .on_click(
                                    cx.listener(|view, _, window, cx| view.add_typed(window, cx)),
                                ),
                        )
                        .child(
                            button(
                                "refresh-model-catalog",
                                if self.pending == Some(Job::Discover) {
                                    "Refreshing…"
                                } else {
                                    "Refresh catalog"
                                },
                            )
                            .disabled(!can_edit)
                            .on_click(cx.listener(
                                |view, _, window, cx| {
                                    view.notice = None;
                                    view.request(Job::Discover, Request::Models, window, cx);
                                },
                            )),
                        ),
                )
                .when(empty, |body| {
                    body.child(
                        arcade::card(palette).child(
                            div()
                                .text_sm()
                                .text_color(rgb(palette.muted))
                                .child("No unstarred models match."),
                        ),
                    )
                })
                .children(shown.map(|(index, alias)| {
                    let alias = alias.to_owned();
                    button(("star-model-alias", index), alias.clone())
                        .accessibility_label(format!("Star {alias}"))
                        .disabled(!can_edit)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if let Some(draft) = view.editable() {
                                draft.add(&alias);
                                cx.notify();
                            }
                        }))
                }))
                .when(results.next().is_some(), |body| {
                    body.child(button("more-model-aliases", "Show more models").on_click(
                        cx.listener(|view, _, _, cx| {
                            view.catalog_limit += CATALOG_PAGE;
                            cx.notify();
                        }),
                    ))
                });
            footer = footer.child(
                arcade::primary_keycap(
                    button(
                        "save-starred-models",
                        if self.pending == Some(Job::Save) {
                            "Saving…"
                        } else {
                            "Save starred models"
                        },
                    ),
                    palette,
                )
                .disabled(!can_edit)
                .on_click(cx.listener(|view, _, window, cx| {
                    if let Some(request) = view.draft.as_ref().and_then(Draft::save_request) {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                        view.notice = None;
                        view.request(Job::Save, request, window, cx);
                    }
                })),
            );
        } else {
            footer = footer.child(
                arcade::primary_keycap(
                    button(
                        "reload-starred-models",
                        if busy {
                            "Loading…"
                        } else {
                            "Reload from host"
                        },
                    ),
                    palette,
                )
                .w_full()
                .disabled(busy)
                .on_click(cx.listener(|view, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    view.notice = None;
                    view.request(Job::Load, Request::ReadRows, window, cx);
                })),
            );
        }
        column().flex_1().child(body).child(footer.flex_shrink_0())
    }
}
