//! Requests keep their own input entities until their runtime resolves them.
use super::workbench::Workbench;
use crate::appearance::Step;
use crate::{
    appearance::Palette,
    col,
    kit::{button, choice_button, copy_message},
    row, small,
};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{
    ActiveTheme as _, Disableable,
    button::{Button, ButtonVariant, ButtonVariants},
    input::{Input, InputEvent, InputState},
    scroll::ScrollableElement as _,
};
use ox_desk_core::actions::Action as DeskAction;
use ox_desk_core::runtime::{RequestId, Runtime};

pub(super) struct AnswerField {
    input: Entity<InputState>,
    selected: Vec<String>,
}

fn open_code_answers(selected: &[String], custom: &str, multiple: bool) -> Vec<String> {
    if custom.trim().is_empty() {
        return selected.to_vec();
    }
    if !multiple {
        return vec![custom.to_owned()];
    }
    let mut answers = selected.to_vec();
    if !answers.iter().any(|answer| answer == custom) {
        answers.push(custom.to_owned());
    }
    answers
}

/// Header of the approval card, e.g. "Needs you · 2 of 3".
fn needs_you_label(index: usize, count: usize) -> String {
    if count <= 1 {
        "Needs you".into()
    } else {
        format!("Needs you · {} of {count}", index + 1)
    }
}

/// The host raises other requests with the same prefix (a session switching
/// to YOLO, commands on a linked host); only a worker start waits for YOLO.
fn worker_waits_for_yolo(ask: &ox_desk_core::asks::Ask) -> bool {
    ask.waits_for_yolo() && ask.title().ends_with(" worker in YOLO?")
}

/// Header of the card. A worker waiting for YOLO names its wait instead of the count.
fn card_kicker(yolo: bool, index: usize, count: usize) -> String {
    if yolo {
        "Worker waits for YOLO".into()
    } else {
        needs_you_label(index, count)
    }
}

/// Session-wide or always-on grants. They are styled apart from one-off decisions.
fn is_broad_grant(label: &str) -> bool {
    let label = label.to_ascii_lowercase();
    label.starts_with("allow")
        && ["always", "session", "turn", "yolo", "forever"]
            .iter()
            .any(|word| label.contains(word))
}

/// A pre-formatted block of command or diff text with a fixed inset look.
fn code_block(p: Palette, id: impl Into<ElementId>, text: String, cx: &App) -> Stateful<Div> {
    div()
        .id(id)
        .min_w_0()
        .overflow_x_scroll()
        .whitespace_nowrap()
        .p_2()
        .rounded(px(2.))
        .border_1()
        .border_color(rgb(p.line))
        .bg(rgb(p.bg))
        .font_family(cx.theme().mono_font_family.clone())
        .text_size(p.text(Step::Ui))
        .text_color(rgb(p.fg))
        .child(text)
}

impl Workbench {
    pub(super) fn submit_question_answers(&mut self, id: RequestId, cx: &mut Context<Self>) {
        let Some(store) = self.store.as_ref() else {
            return;
        };
        if store.answering_ask(&id) {
            return;
        }
        let Some(fields) = self.answer_fields.get(&id) else {
            return;
        };
        let action = if store.profile().route.runtime == Runtime::OpenCode {
            let Some(ask) = store.asks().iter().find(|ask| ask.id == id) else {
                return;
            };
            let answers = ask
                .questions
                .iter()
                .zip(fields)
                .map(|(q, field)| {
                    let input = field.input.read(cx).value();
                    let custom = if q.is_other { input.as_ref() } else { "" };
                    open_code_answers(&field.selected, custom, q.multi_select)
                })
                .collect();
            DeskAction::AnswerOpenCodeQuestions(id, answers)
        } else {
            let values = fields
                .iter()
                .map(|f| f.input.read(cx).value().to_string())
                .collect();
            DeskAction::AnswerQuestions(id, values)
        };
        self.action(cx, action);
    }

    pub(super) fn visible_ask_index(&self, store: &ox_desk_core::store::Store) -> usize {
        let asks = store.asks();
        self.focused_ask
            .as_ref()
            .and_then(|id| asks.iter().position(|a| &a.id == id))
            .or_else(|| {
                asks.iter()
                    .position(|a| a.thread.as_deref() == store.selected())
            })
            .unwrap_or(0)
    }
    pub(super) fn ask_sheet(
        &mut self,
        width: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let store = self.store.as_ref()?;
        let asks = store.asks();
        self.answer_fields
            .retain(|id, _| asks.iter().any(|ask| ask.id == *id));
        let index = self.visible_ask_index(store);
        let ask = asks.get(index)?;
        let p = Palette::get(cx);
        let id = ask.id.clone();
        let answering = store.answering_ask(&id);
        let request = SharedString::from(format!("request-details-{id:?}"));
        let route = store.thread_route(ask.thread.as_deref());
        let owner = ask.thread.as_deref().unwrap_or("Project");
        let title = store
            .threads()
            .iter()
            .find(|t| t.id == owner)
            .map(|t| t.title())
            .unwrap_or(owner);
        let detail = store.ask_preview(ask);

        // Code the person is asked to approve: the resolved command or diff, then the request detail.
        let detail = detail.or_else(|| {
            ask.command.as_ref().and_then(|approval| {
                (!ask.detail.contains(&approval.command)).then(|| approval.command.clone())
            })
        });
        let mut code: Vec<String> = detail.into_iter().collect();
        if !ask.detail.is_empty() {
            code.push(ask.detail.clone());
        }

        let mut body = col().gap_2().flex_1().min_w_0();
        let host = self.host_caption.as_deref().unwrap_or_else(|| {
            self.link
                .remote()
                .map_or("This computer", |host| host.name.as_str())
        });
        let directory = ask
            .command
            .as_ref()
            .and_then(|approval| approval.cwd.as_ref())
            .unwrap_or(&store.profile().project);
        let project = directory
            .file_name()
            .unwrap_or(directory.as_os_str())
            .to_string_lossy();
        let mut heading = row()
            .gap_2()
            .flex_shrink_0()
            .child(
                small(
                    p,
                    card_kicker(worker_waits_for_yolo(ask), index, asks.len()),
                )
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(p.warning))
                .flex_shrink_0(),
            )
            .child(small(p, format!("{host} / {project}")).min_w_0().truncate());
        if asks.len() > 1 {
            let next = asks[(index + 1) % asks.len()].id.clone();
            heading = heading.child(crate::kit::toolbar_button(
                p,
                "next-request",
                "Next request",
                true,
                cx.listener(move |s, _, _, cx| {
                    s.focused_ask = Some(next.clone());
                    cx.notify();
                }),
            ));
        }
        body = body.child(
            div()
                .text_size(p.text(Step::Ui))
                .font_weight(FontWeight::SEMIBOLD)
                .child(ask.title().to_owned()),
        );
        // The one-off command detail already names its directory.
        let place = if repeats_directory(&code, directory) {
            String::new()
        } else {
            format!(" · {}", directory.display())
        };
        let raw = (!code.is_empty()).then(|| code.join("\n"));
        for (i, text) in code.into_iter().enumerate() {
            body = body.child(code_block(p, ("ask-code", i), text, cx));
        }
        body = body.child(
            row()
                .flex_wrap()
                .justify_between()
                .gap_1()
                .child(small(
                    p,
                    if ask.thread.as_deref() == store.selected() {
                        format!("Requested by {}{place}", route.label())
                    } else {
                        format!("{title} · {}{place}", route.label())
                    },
                ))
                .when_some(raw, |line, raw| {
                    let host = self.link.remote().map(|host| &host.id);
                    let key = format!(
                        "request/{host:?}/{:?}/{:?}/{owner}/{id:?}",
                        store.profile().project,
                        route,
                    );
                    line.child(copy_message(p, "ask-copy", key, &raw))
                }),
        );

        // Keep one-off choices pinned. Broader grants and their descriptions
        // remain with the scrollable request details.
        let decisions = ask.decisions();
        let mut footer = row().flex_wrap().justify_end().gap_1();
        let mut grants = col().gap_1();
        let has_one_off = decisions
            .iter()
            .any(|choice| !is_broad_grant(&choice.label));
        for (index, decision) in decisions.iter().enumerate() {
            let broad = is_broad_grant(&decision.label);
            let in_details = broad && has_one_off;
            let denied = ask
                .command
                .as_ref()
                .is_some_and(|command| command.decline == index)
                || ask.lock_screen().is_some_and(|pair| pair.deny == index);
            let tone = if broad {
                p.warning
            } else if denied {
                p.error
            } else {
                p.fg
            };
            let mut label_row = row().min_w_0().gap_2().child(
                div()
                    .min_w_0()
                    .text_color(rgb(tone))
                    .child(decision.label.clone()),
            );
            if index < 4 {
                label_row = label_row.child(
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(p.text(Step::Label))
                        .px_1()
                        .border_1()
                        .border_color(rgb(if broad { p.warning } else { p.muted }))
                        .text_color(rgb(if broad { p.warning } else { p.muted }))
                        .child(format!("[{}]", index + 1)),
                );
            }
            let id = id.clone();
            let action = Button::new(("ask-decision", index))
                .with_variant(ButtonVariant::Secondary)
                .h(px(32.))
                .max_w_full()
                .border_1()
                .border_color(rgb(if broad { p.warning } else { p.line }))
                .tab_stop(true)
                .disabled(answering)
                .accessibility_label(decision.label.clone())
                .on_click(cx.listener(move |s, _, _, cx| {
                    s.action(cx, DeskAction::AnswerAsk(id.clone(), index))
                }))
                .child(label_row);
            if in_details {
                grants = grants.child(action.outline()).children(
                    decision
                        .detail
                        .iter()
                        .map(|detail| small(p, detail.clone())),
                );
            } else {
                footer = footer.child(if broad { action.outline() } else { action });
                body = body.children(
                    decision
                        .detail
                        .iter()
                        .map(|detail| small(p, format!("{} · {detail}", decision.label))),
                );
            }
        }
        body = body.child(grants);
        if let Some(command) = &ask.command
            && let Some(thread) = &ask.thread
            && let Some(token) = store.command_review_token(&id)
        {
            if self.link.remote().is_none() {
                if let Some(review) = super::terminal_review::Review::approval(command)
                    && review.local_available()
                {
                    let source = super::terminal_review::Source::Approval {
                        id: id.clone(),
                        token: token.to_owned(),
                        thread: thread.clone(),
                    };
                    body = body.child(small(p, review.directory_label()));
                    footer = footer.child(button(
                        p,
                        "terminal-approval",
                        "Review in OX terminal…",
                        false,
                        self.inline_terminal_available(thread),
                        cx.listener(move |s, _, _, cx| {
                            s.review_tool_command(source.clone(), review.clone(), cx);
                        }),
                    ));
                }
            } else if ask.questions.is_empty()
                && ox_host_web::terminal_command::approved_sudo(command).is_some()
            {
                let (thread, id, token) = (thread.clone(), id.clone(), token.to_owned());
                footer = footer.child(button(
                    p,
                    "paired-terminal-approval",
                    "Review in OX terminal…",
                    false,
                    self.inline_terminal_available(&thread),
                    cx.listener(move |s, _, window, cx| {
                        s.review_paired_approval(
                            thread.clone(),
                            id.clone(),
                            token.clone(),
                            window,
                            cx,
                        );
                    }),
                ));
            }
        }
        if !ask.questions.is_empty() {
            let structured = store.profile().route.runtime == Runtime::OpenCode;
            let fields = self.answer_fields.entry(id.clone()).or_insert_with(|| {
                ask.questions
                    .iter()
                    .map(|q| {
                        let placeholder = if structured { "Custom answer" } else { "" };
                        let input = crate::kit::field("", placeholder, q.is_secret, window, cx);
                        if structured && q.is_other {
                            cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
                                if matches!(event, InputEvent::Change) {
                                    cx.notify();
                                }
                            })
                            .detach();
                        }
                        AnswerField {
                            input,
                            selected: Vec::new(),
                        }
                    })
                    .collect()
            });
            for (i, (q, field)) in ask.questions.iter().zip(fields.iter()).enumerate() {
                body = body.child(div().child(q.question.clone()));
                let choices = q.options.as_deref().unwrap_or_default();
                for (j, choice) in choices.iter().enumerate() {
                    let multi = q.multi_select;
                    let label = choice.label.clone();
                    let input = field.input.clone();
                    let request = structured.then(|| id.clone());
                    body = body.child(
                        col()
                            .child(choice_button(
                                p,
                                SharedString::from(format!("question-{i}-{j}")),
                                label.clone(),
                                if structured {
                                    field.selected.contains(&label)
                                        && (multi || input.read(cx).value().trim().is_empty())
                                } else {
                                    ox_desk_core::asks::choice_selected(
                                        &input.read(cx).value(),
                                        &label,
                                        multi,
                                    )
                                },
                                true,
                                cx.listener(move |s, _, window, cx| {
                                    if let Some(request) = &request {
                                        let Some(field) = s
                                            .answer_fields
                                            .get_mut(request)
                                            .and_then(|fields| fields.get_mut(i))
                                        else {
                                            return;
                                        };
                                        if !multi {
                                            let was_selected = field.selected.contains(&label)
                                                && input.read(cx).value().trim().is_empty();
                                            field.selected.clear();
                                            if !was_selected {
                                                field.selected.push(label.clone());
                                            }
                                            input.update(cx, |f, cx| f.set_value("", window, cx));
                                        } else if let Some(pos) = field
                                            .selected
                                            .iter()
                                            .position(|answer| *answer == label)
                                        {
                                            field.selected.remove(pos);
                                        } else {
                                            field.selected.push(label.clone());
                                        }
                                    } else {
                                        input.update(cx, |f, cx| {
                                            let value = ox_desk_core::asks::toggle_choice(
                                                &f.value(),
                                                &label,
                                                multi,
                                            );
                                            f.set_value(value, window, cx)
                                        });
                                    }
                                    cx.notify();
                                }),
                            ))
                            .child(small(p, choice.description.clone())),
                    );
                }
                if q.is_other || (!structured && choices.is_empty()) {
                    let input = Input::new(&field.input);
                    body = if structured && crate::platform::layout_probe::active() {
                        body.child(crate::platform::layout_probe::mark_element(
                            div().relative().child(input),
                            &SharedString::from(format!("question-custom-{i}")).into(),
                            &"Custom answer".into(),
                            true,
                        ))
                    } else {
                        body.child(input)
                    };
                }
            }
            let skip = structured
                && fields.iter().zip(&ask.questions).all(|(field, q)| {
                    field.selected.is_empty()
                        && (!q.is_other || field.input.read(cx).value().trim().is_empty())
                });
            footer = footer.child(button(
                p,
                "submit-answers",
                if skip {
                    "Skip questions"
                } else {
                    "Submit answers"
                },
                false,
                !answering,
                cx.listener(move |s, _, _, cx| {
                    s.submit_question_answers(id.clone(), cx);
                }),
            ));
        }

        let height = window.viewport_size().height;
        let questions = !ask.questions.is_empty();
        let detail_limit = detail_limit(height, width, questions);
        let sheet = crate::kit::inline_sheet(p, "ask-sheet")
            .track_focus(&self.approval_focus)
            .relative()
            .gap(px(crate::kit::SPACE_S))
            .px(px(crate::kit::SPACE_M))
            .py(px(crate::kit::SPACE_S))
            .pl(px(crate::kit::SPACE_L))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top_2()
                    .bottom_2()
                    .w(px(2.))
                    .bg(rgb(p.warning)),
            )
            .child(heading)
            .child(
                // Without a height of its own the area fills the card and squeezes the
                // decisions below it.
                div()
                    .h_auto()
                    .min_w_0()
                    .max_h(detail_limit)
                    // The bar says that a cut-off request goes on below.
                    .child(body)
                    .overflow_y_scrollbar()
                    .id(request),
            )
            .when(!decisions.is_empty() || questions, |sheet| {
                sheet.child(
                    div()
                        .id("request-decisions")
                        .flex_shrink_0()
                        .max_h((height * 0.23).max(px(38.)))
                        .overflow_y_scroll()
                        .child(footer),
                )
            });
        Some(sheet.into_any_element())
    }
}

/// The most height the request details take before they scroll. Questionnaires get more
/// room, while compact approvals leave the live turn visible. Only the details shrink when
/// the pane is short.
fn detail_limit(height: Pixels, width: Pixels, questions: bool) -> Pixels {
    if questions {
        (height * 0.40).clamp(px(64.), px(430.))
    } else if height < px(580.) || width < px(400.) {
        px(68.)
    } else {
        // An ordinary one-line command with its directory and prefix rule fits at 900 px.
        (height * 0.34).min(px(320.))
    }
}

/// Whether a line of the shown request is this directory, on its own or as "cwd: …".
fn repeats_directory(code: &[String], directory: &std::path::Path) -> bool {
    let directory = directory.to_string_lossy();
    code.iter().flat_map(|text| text.lines()).any(|line| {
        line.trim()
            .strip_suffix(directory.as_ref())
            .is_some_and(|label| label.is_empty() || label.ends_with([' ', ':']))
    })
}

#[cfg(test)]
mod tests {
    use super::{
        card_kicker, detail_limit, is_broad_grant, needs_you_label, open_code_answers,
        repeats_directory,
    };

    #[test]
    fn a_tall_window_shows_more_of_a_request_and_a_short_one_keeps_the_turn_visible() {
        use gpui::px;
        assert_eq!(detail_limit(px(900.), px(900.), false), px(306.));
        assert_eq!(detail_limit(px(2000.), px(900.), false), px(320.));
        assert_eq!(detail_limit(px(500.), px(900.), false), px(68.));
        assert_eq!(detail_limit(px(900.), px(380.), false), px(68.));
        assert_eq!(detail_limit(px(900.), px(900.), true), px(360.));
    }

    #[test]
    fn the_directory_is_named_once() {
        let directory = std::path::Path::new("/work/ox");
        let shown = |text: &str| repeats_directory(&[text.to_owned()], directory);
        assert!(shown("cargo test\nWorking directory: /work/ox"));
        assert!(shown("/work/ox"));
        assert!(!shown("cat /work/ox/README.md"));
        assert!(!shown("cd /elsewhere/work/ox"));
    }

    #[test]
    fn open_code_answers_keep_literal_labels_and_custom_text() {
        let choices = ["North, East".into(), "South".into()];
        assert_eq!(
            open_code_answers(&choices, "From here, continue", true),
            ["North, East", "South", "From here, continue"]
        );
        assert_eq!(open_code_answers(&choices, "South", true), choices);
        assert_eq!(
            open_code_answers(&choices[..1], " From here, continue ", false),
            [" From here, continue "]
        );
        assert!(open_code_answers(&[], " ", false).is_empty());
    }

    #[test]
    fn header_counts_pending_requests() {
        assert_eq!(needs_you_label(0, 1), "Needs you");
        assert_eq!(needs_you_label(0, 3), "Needs you · 1 of 3");
        assert_eq!(needs_you_label(2, 3), "Needs you · 3 of 3");
    }

    #[test]
    fn yolo_wait_gets_its_own_kicker() {
        assert_eq!(card_kicker(true, 1, 3), "Worker waits for YOLO");
        assert_eq!(card_kicker(false, 1, 3), "Needs you · 2 of 3");
    }

    #[test]
    fn broad_grants_are_separated_from_one_off_decisions() {
        for label in [
            "Allow for this session",
            "Allow for this turn",
            "Allow always",
            "Allow YOLO for this worker",
        ] {
            assert!(is_broad_grant(label), "{label} should be a broad grant");
        }
        for label in [
            "Allow once",
            "Allow tool call",
            "Deny",
            "Decline",
            "Cancel turn",
        ] {
            assert!(!is_broad_grant(label), "{label} should be one-off");
        }
    }
}
