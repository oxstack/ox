use super::*;
use ox_desk_core::{
    host_protocol::{REVIEW_GUIDE_CAPABILITY, SIDE_CHAT_CAPABILITY},
    review_guide::*,
    side_chat::*,
};

impl Workbench {
    pub(in crate::views) fn watch_guide(&mut self, window: &Window, cx: &mut Context<Self>) {
        let watching = self.front
            && window.is_visible()
            && window.is_window_active()
            && self
                .store
                .as_ref()
                .and_then(|s| s.selected().and_then(|id| s.review_tools(id)))
                .is_some_and(|t| t.boards.panel.is_some())
            || self.front
                && window.is_window_active()
                && window.is_visible()
                && self.review.open
                && self
                    .store
                    .as_ref()
                    .and_then(|store| store.selected())
                    .and_then(|id| self.store.as_ref()?.review_tools(id)?.guide.as_ref())
                    .is_some_and(|g| g.status == ReviewGuideStatus::Ready && !g.stale);
        if !watching {
            self.review.watch = None;
        } else if self.review.watch.is_none() {
            self.review.watch = Some(cx.spawn(async move |view, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(5))
                        .await;
                    if view
                        .update(cx, |s, cx| {
                            s.review_change(
                                |store, id| {
                                    if store
                                        .review_tools(id)
                                        .is_some_and(|t| t.boards.panel.is_some())
                                    {
                                        store.refresh_board(id)
                                    } else {
                                        store.recheck_guide(id)
                                    }
                                },
                                cx,
                            )
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
    }
    pub(super) fn review_change(
        &mut self,
        edit: impl FnOnce(&mut ox_desk_core::store::Store, &str),
        cx: &mut Context<Self>,
    ) {
        if let Some(store) = &mut self.store
            && let Some(owner) = store.selected().map(str::to_owned)
        {
            edit(store, &owner);
            cx.notify()
        }
    }
    pub(in crate::views) fn ask_beside(
        &mut self,
        anchor: SideChatAnchor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(store) = self.store.as_ref()
            && let Some(id) = store.selected()
            && store.review_tools(id).and_then(|t| t.anchor.as_ref()) == Some(&anchor)
            && let Some(editor) = self.review.chat_input.get(id)
        {
            editor.read(cx).focus_handle(cx).focus(window, cx);
            return;
        }
        self.review_change(|store, id| store.open_side_chat(id, anchor), cx);
        let editor = field("", "Ask a question…", false, window, cx);
        cx.subscribe_in(&editor, window, |s, editor, event, w, cx| {
            if matches!(
                event,
                gpui_component::input::InputEvent::PressEnter { shift: false, .. }
            ) && let Some(id) = s.store.as_ref().and_then(|store| store.selected())
                && s.review.chat_input.get(id) == Some(editor)
                && s.store
                    .as_ref()
                    .and_then(|store| store.review_tools(id))
                    .is_some_and(|t| {
                        t.anchor.is_some()
                            && !t
                                .chat
                                .as_ref()
                                .is_some_and(|c| c.status == SideChatStatus::Generating)
                    })
            {
                s.submit_question(w, cx);
            }
        })
        .detach();
        editor.read(cx).focus_handle(cx).focus(window, cx);
        if let Some(owner) = self.store.as_ref().and_then(|s| s.selected()) {
            self.review.chat_input.insert(owner.to_owned(), editor);
        }
    }
    fn submit_question(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self
            .store
            .as_ref()
            .and_then(|store| store.selected())
            .and_then(|id| self.review.chat_input.get(id))
            .cloned()
        {
            let question = editor.read(cx).value().to_string();
            let mut sent = false;
            self.review_change(|store, id| sent = store.ask_side_chat(id, question), cx);
            if sent {
                editor.update(cx, |ed, cx| ed.set_value("", w, cx));
            }
        }
    }
    pub(in crate::views) fn side_toggle(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let store = self.store.as_ref()?;
        store
            .has_capability(store.selected()?, SIDE_CHAT_CAPABILITY)
            .then(|| {
                crate::kit::toolbar_button(
                    Palette::get(cx),
                    "side-chat",
                    "Side chat",
                    true,
                    cx.listener(|s, _, w, cx| s.ask_beside(SideChatAnchor::General, w, cx)),
                )
                .into_any_element()
            })
    }
    fn model_options(&self, p: Palette, owner: &str, cx: &Context<Self>) -> Div {
        let store = self.store.as_ref().unwrap();
        let t = store.review_tools(owner);
        let label = t.map_or_else(|| "Thread model".into(), |t| t.label());
        let mut group = col().gap_1().min_w_0().child(button(
            p,
            "review-model",
            label,
            false,
            true,
            cx.listener(|s, _, _, cx| {
                s.review_change(
                    |store, id| {
                        let t = store.review_tools_mut(id);
                        t.picking = !t.picking
                    },
                    cx,
                )
            }),
        ));
        if t.is_some_and(|t| t.picking) {
            let choices = store.review_choices(owner, store.review_routes().to_vec());
            let mut options = col()
                .id("review-choices")
                .overflow_y_scroll()
                .max_h(px(200.))
                .gap_1()
                .child(button(
                    p,
                    "review-default",
                    "Thread model",
                    false,
                    true,
                    cx.listener(|s, _, _, cx| {
                        s.review_change(
                            |store, id| {
                                let t = store.review_tools_mut(id);
                                t.route = None;
                                t.model = None;
                                t.picking = false
                            },
                            cx,
                        )
                    }),
                ));
            for (i, (route, model)) in choices.into_iter().enumerate() {
                let label = format!("{} {}", route.label(), model.as_deref().unwrap_or_default());
                options = options.child(button(
                    p,
                    ("review-route", i),
                    label,
                    false,
                    true,
                    cx.listener(move |s, _, _, cx| {
                        s.review_change(
                            |store, id| {
                                let t = store.review_tools_mut(id);
                                t.route = Some(route.clone());
                                t.model = model.clone();
                                t.picking = false
                            },
                            cx,
                        )
                    }),
                ))
            }
            group = group.child(options)
        }
        group
    }
    pub(in crate::views) fn side_drawer(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let store = self.store.as_ref()?;
        let owner = store.selected()?;
        let t = store.review_tools(owner)?;
        let anchor = t.anchor.as_ref()?;
        let input_field = self.review.chat_input.get(owner)?;
        let p = Palette::get(cx);
        let mut body = col()
            .id("side-messages")
            .overflow_y_scroll()
            .min_h_0()
            .flex_1()
            .gap_3();
        let mut sending = false;
        if let Some(chat) = &t.chat {
            sending = chat.status == SideChatStatus::Generating;
            for (i, m) in chat.messages.iter().enumerate() {
                let chip = m.chip();
                let mut card = col()
                    .min_w_0()
                    .gap_2()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(if m.assistant { p.raised } else { p.nav }))
                    .child(
                        micro_label(
                            p,
                            if m.assistant {
                                m.source()
                            } else {
                                "You".into()
                            },
                        )
                        .text_color(rgb(p.accent)),
                    )
                    .child(m.text.clone());
                if m.assistant {
                    card = card.child(button(
                        p,
                        ("bring-answer", i),
                        "Bring answer back",
                        i + 1 == chat.messages.len(),
                        true,
                        cx.listener(move |s, _, _, cx| {
                            s.review_change(
                                |store, id| {
                                    if store.contexts(Some(id)).len()
                                        >= ox_desk_core::mentions::MAX_QUEUE_DEPTH
                                    {
                                        store.post_notice(
                                            "Remove a draft attachment before adding another.",
                                        );
                                        return;
                                    }
                                    store.contexts_mut(Some(id)).push(chip.clone());
                                    store.review_tools_mut(id).added = true
                                },
                                cx,
                            );
                            s.schedule_draft_save(cx);
                        }),
                    ))
                }
                body = body.child(card)
            }
            if let Some(e) = &chat.error {
                body = body.child(small(p, e.clone()))
            }
            if sending {
                body = body.child(small(p, "Thinking…"))
            }
        } else {
            body = body.child(small(
                p,
                "Ask a follow-up here. Only answers you bring back enter your draft.",
            ))
        }
        let controls = row()
            .flex_wrap()
            .gap_1()
            .child(button(
                p,
                "side-new",
                "New",
                false,
                true,
                cx.listener(|s, _, w, cx| {
                    s.review_change(
                        |store, id| {
                            store.review_command(id, Action::ClearSideChat(id.into()));
                        },
                        cx,
                    );
                    s.ask_beside(SideChatAnchor::General, w, cx)
                }),
            ))
            .child(button(
                p,
                "side-clear",
                "Clear",
                false,
                true,
                cx.listener(|s, _, _, cx| {
                    s.review_change(
                        |store, id| {
                            store.review_command(id, Action::ClearSideChat(id.into()));
                        },
                        cx,
                    )
                }),
            ))
            .child(button(
                p,
                "side-close",
                "Close",
                false,
                true,
                cx.listener(|s, _, _, cx| {
                    s.review_change(
                        |store, id| {
                            store.review_command(id, Action::CloseSideChat(id.into()));
                        },
                        cx,
                    )
                }),
            ));
        Some(
            col()
                .size_full()
                .bg(rgb(p.panel))
                .text_color(rgb(p.fg))
                .p_3()
                .gap_3()
                .child(
                    row()
                        .flex_wrap()
                        .justify_between()
                        .gap_2()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child("Side chat"))
                        .child(controls),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .rounded_md()
                        .bg(rgb(p.nav))
                        .p_2()
                        .text_color(rgb(p.accent))
                        .child(anchor.label()),
                )
                .child(
                    row()
                        .flex_wrap()
                        .gap_2()
                        .child(small(p, "Second opinion"))
                        .child(self.model_options(p, owner, cx)),
                )
                .child(body)
                .when(t.added, |v| v.child(small(p, "Added to your draft")))
                .child(input(input_field))
                .child(button(
                    p,
                    "side-send",
                    if sending { "Cancel" } else { "Ask" },
                    false,
                    true,
                    cx.listener(move |s, _, w, cx| {
                        if sending {
                            s.review_change(
                                |store, id| {
                                    store.review_command(id, Action::CancelSideChat(id.into()));
                                },
                                cx,
                            );
                            return;
                        }
                        s.submit_question(w, cx);
                    }),
                ))
                .into_any_element(),
        )
    }
    pub(super) fn tour(
        &self,
        p: Palette,
        owner: &str,
        scope: GitDiffScope,
        recorded: bool,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let store = self.store.as_ref()?;
        if !store.has_capability(owner, REVIEW_GUIDE_CAPABILITY) {
            return None;
        }
        let t = store.review_tools(owner);
        let guide = t
            .filter(|t| t.tour)
            .and_then(|t| t.guide.as_ref())
            .filter(|g| g.request.scope == scope && g.request.recorded_turn == recorded);
        let busy = guide.is_some_and(|g| g.status == ReviewGuideStatus::Generating);
        let mut rail = col()
            .min_w_0()
            .gap_2()
            .child(micro_label(p, "GUIDED TOUR").text_color(rgb(p.accent)))
            .child(
                row()
                    .flex_wrap()
                    .gap_2()
                    .child(button(
                        p,
                        "guide-me",
                        if busy {
                            "Cancel"
                        } else if guide.is_some() {
                            "Refresh tour"
                        } else {
                            "Guide me"
                        },
                        false,
                        true,
                        cx.listener(move |s, _, _, cx| {
                            s.review.jump = None;
                            s.review_change(
                                |store, id| {
                                    if busy {
                                        store.review_command(
                                            id,
                                            Action::CancelReviewGuide(id.into()),
                                        );
                                    } else {
                                        store.guide_me(id, scope.clone(), recorded)
                                    }
                                },
                                cx,
                            )
                        }),
                    ))
                    .child(self.model_options(p, owner, cx)),
            );
        if let Some(g) = guide {
            rail = rail.p_3().bg(rgb(p.nav)).rounded_md();
            if busy {
                rail = rail.child(small(p, "Generating tour…"))
            }
            if let Some(e) = &g.error {
                rail = rail.child(small(p, e.clone()))
            }
            if g.stale {
                rail = rail.child(crate::kit::banner_tone(
                    p,
                    "guide-stale",
                    p.warning,
                    "Stale · Changes since this tour",
                ))
            }
            let i = t.unwrap().step;
            if let Some(step) = g.steps.get(i) {
                let mut nav = row().flex_wrap().gap_2().child(
                    micro_label(p, format!("Step {}/{}", i + 1, g.steps.len()))
                        .text_color(rgb(p.accent)),
                );
                for (label, next, enabled) in [
                    ("Prev", i.saturating_sub(1), i > 0),
                    ("Next", i + 1, i + 1 < g.steps.len()),
                ] {
                    nav = nav.child(button(
                        p,
                        label,
                        label,
                        false,
                        enabled,
                        cx.listener(move |s, _, _, cx| {
                            s.review_change(|store, id| store.review_tools_mut(id).step = next, cx)
                        }),
                    ))
                }
                if let Some(risk) = step.risk_label() {
                    nav = nav.child(crate::kit::status_badge(
                        p,
                        match risk {
                            "High" => p.error,
                            "Med" => p.warning,
                            _ => p.success,
                        },
                        risk,
                    ))
                }
                let anchor = SideChatAnchor::step(g, step);
                let target = step.clone();
                let jump_owner = owner.to_owned();
                rail = rail
                    .child(nav)
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(step.title.clone()),
                    )
                    .child(step.explanation.clone())
                    .when_some(step.risk.as_ref().filter(|r| !r.note.is_empty()), |v, r| {
                        v.child(small(p, r.note.clone()))
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(p.accent))
                            .child(format!("{}:{}", step.file, step.line_start)),
                    )
                    .child(
                        row()
                            .flex_wrap()
                            .gap_1()
                            .child(button(
                                p,
                                "guide-jump",
                                "Jump to hunk",
                                false,
                                true,
                                cx.listener(move |s, _, w, cx| {
                                    let anchor = ScrollAnchor::for_handle(s.review.scroll.clone());
                                    s.review.jump =
                                        Some((jump_owner.clone(), target.clone(), anchor.clone()));
                                    anchor.scroll_to(w, cx);
                                    cx.notify()
                                }),
                            ))
                            .when(store.has_capability(owner, SIDE_CHAT_CAPABILITY), |v| {
                                v.child(button(
                                    p,
                                    "guide-ask",
                                    "Ask in side chat",
                                    false,
                                    true,
                                    cx.listener(move |s, _, w, cx| {
                                        s.ask_beside(anchor.clone(), w, cx)
                                    }),
                                ))
                            }),
                    );
            }
        }
        Some(rail)
    }
    pub(super) fn hunk_actions(
        &self,
        mut row: Div,
        key: &FileKey,
        lines: &[patch::Line],
        i: usize,
        cx: &Context<Self>,
    ) -> Div {
        let p = Palette::get(cx);
        if let Some((owner, step, anchor)) = &self.review.jump
            && owner == &key.0
            && self.matches_path(&key.2, &step.file)
            && (step.hunk_header.trim() == lines[i].text.trim()
                || (step.hunk_header.is_empty()
                    && step.offset(
                        &lines
                            .iter()
                            .map(|l| l.text.as_str())
                            .collect::<Vec<_>>()
                            .join("\n"),
                    ) == i))
        {
            row = row
                .child(
                    div()
                        .id(SharedString::from(format!("guided-hunk-{}-{i}", key.2)))
                        .anchor_scroll(Some(anchor.clone())),
                )
                .bg(rgb(p.raised))
                .border_l_2()
                .border_color(rgb(p.accent))
        }
        if self
            .store
            .as_ref()
            .is_some_and(|s| s.has_capability(&key.0, SIDE_CHAT_CAPABILITY))
        {
            let scope =
                self.current_git_diff_request()
                    .unwrap_or_else(|| GitDiffScope::Checkpoint {
                        turn: key.1.clone(),
                    });
            let excerpt = lines[i..]
                .iter()
                .enumerate()
                .take_while(|(n, l)| *n == 0 || !l.text.starts_with("@@"))
                .map(|(_, l)| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let anchor = SideChatAnchor::hunk(scope, key.2.clone(), excerpt);
            row = row.flex_wrap().child(crate::kit::toolbar_button(
                p,
                SharedString::from(format!("ask-{}-{i}", key.2)),
                "Ask in side chat",
                true,
                cx.listener(move |s, _, w, cx| s.ask_beside(anchor.clone(), w, cx)),
            ))
        }
        row
    }
    pub(super) fn matches_path(&self, path: &str, file: &str) -> bool {
        path == file || self.project.join(file) == std::path::Path::new(path)
    }
}
