use super::*;
use ox_desk_core::{
    evidence::ClaimStatus,
    host_protocol::{EVIDENCE_BOARD_CAPABILITY, FLEET_CAPABILITY},
};
impl Mobile {
    pub(in crate::mobile) fn board_is(&self, panel: Panel) -> bool {
        self.showing_review_sheet()
            && self
                .owner()
                .and_then(|id| self.store()?.review_tools(id))
                .is_some_and(|t| t.boards.panel == Some(panel))
    }
    pub(in crate::mobile) fn board_actions(&self, cx: &Context<Self>) -> gpui::Div {
        let mut row = div().flex().flex_wrap().gap_2();
        for (panel, cap, key, label) in [
            (Panel::Fleet, FLEET_CAPABILITY, "fleet", "Run on..."),
            (
                Panel::Evidence,
                EVIDENCE_BOARD_CAPABILITY,
                "evidence",
                "Evidence",
            ),
        ] {
            if self.has_review_tool(cap) {
                row = row.child(button(key, label).on_click(cx.listener(move |a, _, w, cx| {
                    a.conversation_tools_open = false;
                    a.review_sheet.binding = a.turn_review_binding(None);
                    a.review_sheet.prompt = Some(projects_view::Field::new(
                        "Prompt or steering message",
                        "",
                        w,
                        cx,
                    ));
                    a.review_edit(cx, |s, id| {
                        let b = &mut s.review_tools_mut(id).boards;
                        b.candidate = None;
                        b.evidence = None;
                        b.panel = Some(panel);
                        s.refresh_board(id)
                    })
                })))
            }
        }
        row
    }
    fn send_fleet(&mut self, op: FleetAction, cx: &mut Context<Self>) {
        self.review_edit(cx, |s, id| s.fleet_command(id, op))
    }
    pub(super) fn board_view(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let p = Palette::get(cx);
        let s = self.store()?;
        let owner = self.owner()?;
        let b = &s.review_tools(owner)?.boards;
        let panel = b.panel?;
        let header = scroll_rows::across_gutters(div())
            .flex()
            .items_center()
            .gap_2()
            .justify_between()
            .child(div().min_w_0().truncate().child(if panel == Panel::Fleet {
                "OX Fleet"
            } else {
                "Evidence Board"
            }))
            .child(button("refresh-board", "Refresh").min_h(px(44.)).on_click(
                cx.listener(|a, _, _, cx| a.review_edit(cx, |s, id| s.refresh_board(id))),
            ))
            .child(
                button("close-board", "Close")
                    .min_h(px(44.))
                    .on_click(cx.listener(|a, _, _, cx| a.close_review_sheet(cx))),
            );
        let mut view = scroll("board-list");
        if let Some(err) = &b.error {
            view = view.child(arcade::banner(p, Tone::Error, "HOST", err.clone(), cx))
        }
        if panel == Panel::Evidence
            && let Some(label) = b.candidate_label()
        {
            view = view.child(label).child(
                button("back-fleet", "Back to Fleet")
                    .min_h(px(44.))
                    .on_click(
                        cx.listener(|a, _, _, cx| a.review_edit(cx, |s, id| s.back_to_fleet(id))),
                    ),
            );
        }
        if panel == Panel::Evidence {
            view = view
                .child("Advisory only. Evidence never blocks sending, pushing or applying.")
                .child(arcade::section_rule(p, "HOST-EXECUTED FACTS", cx));
            if let Some(board) = &b.evidence {
                if board.facts.is_empty() {
                    view = view.child("No host results yet.")
                }
                for f in board.facts.iter().rev() {
                    let (tone, label) = if f.stale {
                        (Tone::Warning, "STALE")
                    } else if f.exit_code == 0 {
                        (Tone::Success, "PASSED")
                    } else {
                        (Tone::Error, "FAILED")
                    };
                    view = view.child(
                        arcade::card(p)
                            .child(arcade::status_pill(p, tone, label, cx))
                            .child(conversation_rows::selectable(
                                format!("fact-{}", f.id),
                                format!(
                                    "{}\n{} / exit {}{}\n{}",
                                    f.command,
                                    f.host_id,
                                    f.exit_code,
                                    f.duration_label(),
                                    f.counts()
                                ),
                            )),
                    )
                }
                view = view.child(arcade::section_rule(p, "MODEL CLAIMS", cx));
                if board.claims.is_empty() {
                    view = view.child("No verification claims yet.")
                }
                for c in board.claims.iter().rev() {
                    let tone = match c.status {
                        ClaimStatus::VerifiedByFact => Tone::Success,
                        ClaimStatus::Contradicted => Tone::Error,
                        _ => Tone::Warning,
                    };
                    view = view.child(
                        arcade::card(p)
                            .child(arcade::status_pill(p, tone, c.status.label(), cx))
                            .child(conversation_rows::selectable(
                                format!("claim-{}", c.id),
                                c.statement.clone(),
                            )),
                    )
                }
            }
        } else {
            let field = self.review_sheet.prompt.as_ref()?;
            view = view.child(field.view(cx)).child(
                button("pick-targets", format!("Targets ({})", b.targets.len())).on_click(
                    cx.listener(|a, _, _, cx| {
                        a.review_edit(cx, |s, id| {
                            let b = &mut s.review_tools_mut(id).boards;
                            b.picking = !b.picking
                        })
                    }),
                ),
            );
            if b.picking || b.runs.is_empty() {
                view = view.child("Pick at least two targets with workspace access.");
                for (i, (label, t)) in b
                    .choices(s.review_choices(owner, self.directory.routes.clone()))
                    .into_iter()
                    .enumerate()
                {
                    view = view.child(
                        button(("target", i), label)
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .selected(b.targets.contains(&t))
                            .on_click(cx.listener(move |a, _, _, cx| {
                                a.review_edit(cx, |s, id| {
                                    s.review_tools_mut(id).boards.toggle(t.clone())
                                })
                            })),
                    )
                }
            }
            let mut bar = div().flex().flex_wrap().gap_2();
            for (key, label, kind) in [
                ("fan", "Fan out", FleetKind::FanOut),
                (
                    "explore",
                    "Explore alternatives",
                    FleetKind::ParallelFutures,
                ),
            ] {
                let targets = b.targets.clone();
                bar = bar.child(button(key, label).disabled(targets.len() < 2).on_click(
                    cx.listener(move |a, _, _, cx| {
                        if let Some(f) = &a.review_sheet.prompt {
                            a.send_fleet(
                                FleetAction::Start {
                                    kind,
                                    prompt: f.text(cx),
                                    targets: targets.clone(),
                                },
                                cx,
                            )
                        }
                    }),
                ))
            }
            view = view.child(bar);
            if b.runs.len() > 1 {
                let mut history = div().flex().flex_wrap().gap_2();
                for (i, r) in b.runs.iter().enumerate() {
                    let id = r.id.clone();
                    let label = format!(
                        "#{}  {}",
                        b.runs.len() - i,
                        r.prompt.chars().take(18).collect::<String>()
                    );
                    history = history.child(
                        button(("run", i), label)
                            .selected(b.run() == Some(r))
                            .on_click(cx.listener(move |a, _, _, cx| {
                                a.review_edit(cx, |s, owner| {
                                    s.review_tools_mut(owner).boards.switch_run(id.clone())
                                })
                            })),
                    );
                }
                view = view.child(history)
            }
            if let Some(r) = b.run() {
                view = view
                    .child(arcade::section_rule(
                        p,
                        if r.kind == FleetKind::ParallelFutures {
                            "PARALLEL FUTURES"
                        } else {
                            "EXECUTION TREE"
                        },
                        cx,
                    ))
                    .child(conversation_rows::selectable(
                        "fleet-prompt",
                        r.prompt.clone(),
                    ));
                for (i, n) in r.nodes.iter().enumerate() {
                    let selected = b.selected_node() == Some(n);
                    let id = n.id.clone();
                    let mut actions = div().flex().flex_wrap().gap_2().child(
                        button(("inspect", i), "Inspect")
                            .selected(selected)
                            .on_click(cx.listener(move |a, _, _, cx| {
                                a.review_edit(cx, |s, owner| {
                                    s.review_tools_mut(owner).boards.select(id.clone())
                                })
                            })),
                    );
                    if let (Some(session), Some(path)) = (&n.worker_session_id, &n.worktree_path)
                        && n.host == "parent"
                    {
                        let (run_id, node_id) = (r.id.clone(), n.id.clone());
                        actions =
                            actions.child(button(("candidate-evidence", i), "Evidence").on_click(
                                cx.listener(move |a, _, _, cx| {
                                    a.review_edit(cx, |s, id| {
                                        s.candidate_evidence(id, run_id.clone(), node_id.clone())
                                    })
                                }),
                            ));
                        let scope = Scope {
                            project: path.clone(),
                            route: n.route.clone(),
                        };
                        let session = session.clone();
                        actions = actions.child(button(("take", i), "Take over").on_click(
                            cx.listener(move |a, _, w, cx| {
                                a.close_review_sheet(cx);
                                a.open_catalog_row(scope.clone(), session.clone(), w, cx)
                            }),
                        ))
                    }
                    if n.host != "parent"
                        && let Some(worker) = self
                            .linked_workers()
                            .into_iter()
                            .find(|w| w.job.to_string() == n.id)
                    {
                        let history = !n.status.active();
                        actions = actions.child(button(("linked-take", i), "Take over").on_click(
                            cx.listener(move |app, _, w, cx| {
                                if let Some(binding) = app.worker_binding() {
                                    app.close_review_sheet(cx);
                                    app.worker_history = history;
                                    app.linked_workers_owner = Some(binding);
                                    app.navigate(Screen::LinkedWorkers, w, cx);
                                    app.take_over_linked(&worker, w, cx);
                                }
                            }),
                        ));
                    }
                    if n.status.active() {
                        let (run, node) = (r.id.clone(), n.id.clone());
                        actions = actions.child(button(("steer", i), "Steer").on_click(
                            cx.listener(move |a, _, _, cx| {
                                if let Some(f) = &a.review_sheet.prompt {
                                    a.send_fleet(
                                        FleetAction::Steer {
                                            run: run.clone(),
                                            node: node.clone(),
                                            text: f.text(cx),
                                        },
                                        cx,
                                    )
                                }
                            }),
                        ));
                        let op = FleetAction::Cancel {
                            run: r.id.clone(),
                            node: n.id.clone(),
                        };
                        actions =
                            actions.child(button(("cancel", i), "Cancel").on_click(
                                cx.listener(move |a, _, _, cx| a.send_fleet(op.clone(), cx)),
                            ))
                    }
                    let (tone, label) = match n.status {
                        FleetStatus::Completed => (Tone::Success, "COMPLETED"),
                        FleetStatus::Running => (Tone::Accent, "RUNNING"),
                        FleetStatus::Failed => (Tone::Error, "FAILED"),
                        FleetStatus::WaitingForOperator => (Tone::Warning, "NEEDS YOU"),
                        FleetStatus::Queued => (Tone::Muted, "QUEUED"),
                        FleetStatus::Cancelled => (Tone::Muted, "CANCELLED"),
                    };
                    let mut card = arcade::card(p)
                        .child(arcade::status_pill(p, tone, label, cx))
                        .child(conversation_rows::selectable(
                            format!("worker-{}", n.id),
                            format!(
                                "{} / {} / {} / {} s\n{}\n{}\n{}",
                                n.label,
                                n.host,
                                n.model.as_deref().unwrap_or("Default"),
                                n.elapsed_ms / 1000,
                                n.changes(),
                                n.verification(),
                                n.error
                                    .as_ref()
                                    .or(n.review_note.as_ref())
                                    .unwrap_or(&n.summary)
                            ),
                        ))
                        .child(actions);
                    if selected && n.status == FleetStatus::Completed && r.winner_node_id.is_none()
                    {
                        let op = FleetAction::Apply {
                            run: r.id.clone(),
                            node: n.id.clone(),
                            files: vec![],
                        };
                        card = card
                            .child(
                                arcade::primary_keycap(button("apply-winner", "Apply winner"), p)
                                    .on_click(
                                        cx.listener(move |a, _, _, cx| {
                                            a.send_fleet(op.clone(), cx)
                                        }),
                                    ),
                            )
                            .child(arcade::section_rule(p, "CHERRY-PICK", cx));
                        for (j, path) in n.diff_stats.iter().flat_map(|d| &d.files).enumerate() {
                            let path = path.clone();
                            card = card.child(
                                button(("pick", j), path.clone())
                                    .w_full()
                                    .min_w_0()
                                    .truncate()
                                    .selected(b.paths.contains(&path))
                                    .on_click(cx.listener(move |a, _, _, cx| {
                                        a.review_edit(cx, |s, id| {
                                            s.review_tools_mut(id).boards.toggle_path(&path)
                                        })
                                    })),
                            );
                        }
                        if !b.paths.is_empty() {
                            let op = FleetAction::Apply {
                                run: r.id.clone(),
                                node: n.id.clone(),
                                files: b.paths.iter().cloned().collect(),
                            };
                            card = card.child(
                                button("pick-selected", "Cherry-pick selected").on_click(
                                    cx.listener(move |a, _, _, cx| a.send_fleet(op.clone(), cx)),
                                ),
                            );
                        }
                    }
                    view = view.child(card)
                }
            }
        }
        Some(
            column()
                .size_full()
                .child(header)
                .child(view)
                .into_any_element(),
        )
    }
}
