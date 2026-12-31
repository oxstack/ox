use super::*;
use ox_desk_core::fleet::*;
mod boards;
use ox_desk_core::{
    host_protocol::{GitDiffScope, REVIEW_GUIDE_CAPABILITY, SIDE_CHAT_CAPABILITY},
    review_guide::*,
    side_chat::*,
};

#[derive(Default)]
pub(super) struct Sheet {
    binding: Option<turn_review::Binding>,
    prompt: Option<projects_view::Field>,
    chat: Option<projects_view::Field>,
    pub(super) scroll: ScrollHandle,
    pub(super) watch: Option<Task<()>>,
    pub(super) jump: Option<(String, gpui::ScrollAnchor)>,
}
impl Mobile {
    pub(super) fn watch_guide(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.review_sheet.binding.is_some() && !self.showing_review_sheet() {
            self.review_sheet.binding = None;
            self.review_sheet.chat = None;
        }
        let watching = window.is_window_active()
            && self.showing_review_sheet()
            && self
                .owner()
                .and_then(|id| self.store()?.review_tools(id))
                .is_some_and(|t| t.boards.panel.is_some())
            || window.is_window_active()
                && self.screen == Screen::TurnReview
                && self
                    .owner()
                    .and_then(|id| self.store()?.review_tools(id)?.guide.as_ref())
                    .is_some_and(|g| g.status == ReviewGuideStatus::Ready && !g.stale);
        if !watching {
            self.review_sheet.watch = None;
        } else if self.review_sheet.watch.is_none() {
            self.review_sheet.watch = Some(cx.spawn(async move |view, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(5))
                        .await;
                    if view
                        .update(cx, |app, cx| {
                            app.review_edit(cx, |store, id| {
                                if store
                                    .review_tools(id)
                                    .is_some_and(|t| t.boards.panel.is_some())
                                {
                                    store.refresh_board(id)
                                } else {
                                    store.recheck_guide(id)
                                }
                            })
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
    }
    fn review_edit(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut Store, &str)) {
        if let Some(owner) = self.owner().map(str::to_owned)
            && let Some(store) = self.store_mut()
        {
            edit(store, &owner);
            cx.notify()
        }
    }
    pub(super) fn has_review_tool(&self, cap: &str) -> bool {
        self.owner()
            .is_some_and(|id| self.store().is_some_and(|s| s.has_capability(id, cap)))
    }
    pub(super) fn showing_review_sheet(&self) -> bool {
        matches!(self.screen, Screen::TurnReview | Screen::Conversation)
            && self
                .review_sheet
                .binding
                .as_ref()
                .is_some_and(|b| b.is_current(self.scope.as_ref(), self.owner(), &self.origin))
    }
    pub(super) fn open_question(
        &mut self,
        anchor: SideChatAnchor,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.has_review_tool(SIDE_CHAT_CAPABILITY) {
            return;
        }
        self.review_sheet.binding = self.turn_review_binding(None);
        self.review_sheet.chat = Some(projects_view::Field::new("Ask a question", "", w, cx));
        self.review_edit(cx, |s, id| s.open_side_chat(id, anchor));
    }
    pub(super) fn close_review_sheet(&mut self, cx: &mut Context<Self>) {
        self.review_edit(cx, |s, id| s.review_tools_mut(id).boards.panel = None);
        self.review_sheet.prompt = None;
        if self.review_sheet.chat.take().is_some() {
            self.review_edit(cx, |s, id| {
                s.review_command(id, Action::CloseSideChat(id.into()));
            });
        }
        self.review_sheet.binding = None;
        cx.notify()
    }
    pub(super) fn guide_actions(&self, cx: &Context<Self>) -> gpui::Div {
        let mut row = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(self.board_actions(cx));
        if self.has_review_tool(REVIEW_GUIDE_CAPABILITY)
            && let Some(st) = &self.turn_review
        {
            let recorded = st.scope == turn_review::ReviewScope::Turn;
            if let Some(scope) = st.git_diff_request().or_else(|| {
                st.binding
                    .turn
                    .clone()
                    .map(|turn| GitDiffScope::Checkpoint { turn })
            }) {
                row = row.child(button("guide-me", "Guide me").on_click(cx.listener(
                    move |app, _, _, cx| {
                        app.review_sheet.chat = None;
                        app.review_sheet.binding = app.turn_review_binding(None);
                        app.review_edit(cx, |store, id| {
                            if !store
                                .review_tools(id)
                                .and_then(|t| t.guide.as_ref())
                                .is_some_and(|g| {
                                    g.request.scope == scope && g.request.recorded_turn == recorded
                                })
                            {
                                store.guide_me(id, scope.clone(), recorded)
                            }
                        })
                    },
                )))
            }
        }
        if self.has_review_tool(SIDE_CHAT_CAPABILITY) {
            row = row.child(button("ask-review", "Ask in side chat").on_click(
                cx.listener(|app, _, w, cx| app.open_question(SideChatAnchor::General, w, cx)),
            ))
        }
        row
    }
    fn jump_to_step(&mut self, step: &ReviewGuideStep, w: &mut Window, cx: &mut Context<Self>) {
        let Some(st) = &self.turn_review else { return };
        let Some(store) = self.store() else { return };
        let target = if st.scope == turn_review::ReviewScope::Turn {
            st.binding
                .turn
                .as_ref()
                .and_then(|turn| store.transcript(&st.binding.thread)?.reviews.get(turn))
                .and_then(|r| {
                    let (path, _) = r.file_groups().into_iter().find(|(path, _)| {
                        *path == step.file
                            || std::path::Path::new(path)
                                == st.binding.scope.project.join(&step.file)
                    })?;
                    Some((path.to_owned(), step.offset(&r.file_patch(path))))
                })
        } else {
            store
                .git_diff_state()
                .and_then(|s| s.view.as_ref())
                .and_then(|v| v.files.iter().find(|f| f.path == step.file))
                .map(|f| (f.path.clone(), step.offset(&f.diff)))
        };
        if let Some((path, offset)) = target {
            self.stash_active_review_note(cx);
            let st = self.turn_review.as_mut().unwrap();
            if st.shown(&path).is_none() {
                st.toggle(&path)
            }
            st.set_offset(&path, offset);
            self.restore_open_file_review_note(&path, w, cx);
            let anchor = gpui::ScrollAnchor::for_handle(self.review_sheet.scroll.clone());
            anchor.scroll_to(w, cx);
            self.review_sheet.jump = Some((path, anchor));
            self.close_review_sheet(cx);
        }
    }
    pub(super) fn review_overlay(&self, cx: &Context<Self>) -> AnyElement {
        let p = Palette::get(cx);
        if let Some(sheet) = self.board_view(cx) {
            return sheet;
        }
        let chat = self.review_sheet.chat.as_ref();
        let mut view = scroll("review-overlay");
        let header = scroll_rows::across_gutters(div())
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(div().min_w_0().truncate().child(if chat.is_some() {
                "Side chat"
            } else {
                "Guided tour"
            }))
            .child(
                button("review-close", "Close")
                    .on_click(cx.listener(|app, _, _, cx| app.close_review_sheet(cx))),
            );
        if let Some(store) = self.store()
            && let Some(owner) = self.owner()
            && let Some(t) = store.review_tools(owner)
        {
            if let Some(anchor) = t.anchor.as_ref().filter(|_| chat.is_some()) {
                view = view
                    .child(arcade::card(p).min_w_0().truncate().child(anchor.label()))
                    .child(arcade::section_rule(p, "SECOND OPINION", cx))
            }
            view = view.child(button("review-model", t.label()).on_click(cx.listener(
                |a, _, _, cx| {
                    a.review_edit(cx, |s, id| {
                        let t = s.review_tools_mut(id);
                        t.picking = !t.picking
                    })
                },
            )));
            if t.picking {
                view = view.child(
                    button("model-default", "Thread model").on_click(cx.listener(|a, _, _, cx| {
                        a.review_edit(cx, |s, id| {
                            let t = s.review_tools_mut(id);
                            t.route = None;
                            t.model = None;
                            t.picking = false
                        })
                    })),
                );
                for (i, (route, model)) in store
                    .review_choices(owner, self.directory.routes.clone())
                    .into_iter()
                    .enumerate()
                {
                    let label =
                        format!("{} {}", route.label(), model.as_deref().unwrap_or_default());
                    view = view.child(
                        arcade::tappable_card(
                            ("review-route", i),
                            p,
                            t.route.as_ref() == Some(&route) && t.model == model,
                        )
                        .child(div().min_w_0().truncate().child(label))
                        .on_click(cx.listener(move |a, _, _, cx| {
                            a.review_edit(cx, |s, id| {
                                let t = s.review_tools_mut(id);
                                t.route = Some(route.clone());
                                t.model = model.clone();
                                t.picking = false
                            })
                        })),
                    )
                }
            }
            if let Some(field) = chat {
                let mut busy = false;
                if let Some(session) = &t.chat {
                    busy = session.status == SideChatStatus::Generating;
                    for (i, m) in session.messages.iter().enumerate() {
                        let mut card = arcade::card(p)
                            .gap_2()
                            .child(div().min_w_0().truncate().text_color(rgb(p.accent)).child(
                                if m.assistant {
                                    m.source()
                                } else {
                                    "You".into()
                                },
                            ))
                            .child(conversation_rows::selectable(
                                format!("chat-{}-{i}", session.id),
                                m.text.clone(),
                            ));
                        if m.assistant {
                            let chip = m.chip();
                            let b = button(("bring-answer", i), "Bring answer back").min_h(px(44.));
                            let b = if i + 1 == session.messages.len() {
                                arcade::primary_keycap(b, p)
                            } else {
                                b
                            };
                            card = card.child(b.on_click(cx.listener(move |a, _, w, cx| {
                                if !a.bring_answer(chip.clone(), cx) {
                                    return;
                                }
                                a.review_sheet.chat = None;
                                a.review_sheet.binding = None;
                                a.navigate(Screen::Conversation, w, cx)
                            })))
                        }
                        view = view.child(card)
                    }
                    if let Some(error) = &session.error {
                        view = view.child(arcade::banner(
                            p,
                            Tone::Error,
                            "SIDE CHAT",
                            error.clone(),
                            cx,
                        ))
                    }
                }
                view = view.child(field.view(cx)).child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            button("ask-side", if busy { "Cancel" } else { "Ask" }).on_click(
                                cx.listener(move |a, _, w, cx| {
                                    if busy {
                                        a.review_edit(cx, |s, id| {
                                            s.review_command(id, Action::CancelSideChat(id.into()));
                                        });
                                        return;
                                    }
                                    if let Some(field) = &a.review_sheet.chat {
                                        let text = field.text(cx);
                                        let mut sent = false;
                                        a.review_edit(cx, |s, id| sent = s.ask_side_chat(id, text));
                                        if sent && let Some(field) = &a.review_sheet.chat {
                                            field.set(String::new(), w, cx)
                                        }
                                    }
                                }),
                            ),
                        )
                        .child(button("clear-side", "Clear").on_click(cx.listener(
                            |a, _, _, cx| {
                                a.review_edit(cx, |s, id| {
                                    s.review_command(id, Action::ClearSideChat(id.into()));
                                })
                            },
                        ))),
                );
            } else if let Some(g) = &t.guide {
                let req = g.request.clone();
                if g.status == ReviewGuideStatus::Generating {
                    view = view.child("Generating tour…").child(
                        button("cancel-tour", "Cancel").on_click(cx.listener(|a, _, _, cx| {
                            a.review_edit(cx, |s, id| {
                                s.review_command(id, Action::CancelReviewGuide(id.into()));
                            })
                        })),
                    );
                } else {
                    if g.stale {
                        view = view.child(arcade::status_pill(p, Tone::Warning, "Stale", cx))
                    }
                    if let Some(e) = &g.error {
                        view =
                            view.child(arcade::banner(p, Tone::Error, "GUIDED TOUR", e.clone(), cx))
                    }
                    view = view.child(button("refresh-tour", "Refresh tour").on_click(
                        cx.listener(move |a, _, _, cx| {
                            a.review_edit(cx, |s, id| {
                                s.guide_me(id, req.scope.clone(), req.recorded_turn)
                            })
                        }),
                    ));
                    if let Some(step) = g.steps.get(t.step) {
                        let i = t.step;
                        let mut nav = div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .items_center()
                            .child(format!("Step {} of {}", i + 1, g.steps.len()));
                        for (label, next, disabled) in [
                            ("Prev", i.saturating_sub(1), i == 0),
                            ("Next", i + 1, i + 1 == g.steps.len()),
                        ] {
                            nav = nav.child(button(label, label).disabled(disabled).on_click(
                                cx.listener(move |a, _, _, cx| {
                                    a.review_edit(cx, |s, id| s.review_tools_mut(id).step = next)
                                }),
                            ))
                        }
                        let mut card = arcade::card(p)
                            .gap_2()
                            .child(nav)
                            .child(step.title.clone())
                            .child(conversation_rows::selectable(
                                format!("guide-{}-{i}", g.id),
                                step.explanation.clone(),
                            ));
                        if let Some(r) = &step.risk {
                            card = card
                                .child(arcade::status_pill(
                                    p,
                                    match r.level {
                                        RiskLevel::Low => Tone::Success,
                                        RiskLevel::Medium => Tone::Warning,
                                        RiskLevel::High => Tone::Error,
                                    },
                                    step.risk_label().unwrap(),
                                    cx,
                                ))
                                .when(!r.note.is_empty(), |card| card.child(r.note.clone()))
                        }
                        let target = step.clone();
                        let anchor = SideChatAnchor::step(g, step);
                        view = view.child(
                            card.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .child(format!("{}:{}", step.file, step.line_start)),
                            )
                            .child(
                                arcade::primary_keycap(button("jump-hunk", "Jump to hunk"), p)
                                    .on_click(cx.listener(move |a, _, w, cx| {
                                        a.jump_to_step(&target, w, cx)
                                    })),
                            )
                            .when(
                                self.has_review_tool(SIDE_CHAT_CAPABILITY),
                                |v| {
                                    v.child(button("ask-step", "Ask in side chat").on_click(
                                        cx.listener(move |a, _, w, cx| {
                                            a.open_question(anchor.clone(), w, cx)
                                        }),
                                    ))
                                },
                            ),
                        );
                    }
                }
            }
        }
        column()
            .size_full()
            .child(header)
            .child(view)
            .into_any_element()
    }
}
