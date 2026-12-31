use super::*;
use crate::kit::{page_column, status_badge, toolbar_button};
use ox_desk_core::{
    evidence::*,
    fleet::*,
    host_protocol::{EVIDENCE_BOARD_CAPABILITY, FLEET_CAPABILITY},
};

fn card(p: Palette) -> Div {
    col()
        .gap_2()
        .min_w_0()
        .p_4()
        .rounded_md()
        .bg(rgb(p.panel))
        .border_1()
        .border_color(rgb(p.line))
}
impl Workbench {
    pub(in crate::views) fn board_buttons(&self, cx: &Context<Self>) -> Option<Div> {
        let s = self.store.as_ref()?;
        let id = s.selected()?;
        let p = Palette::get(cx);
        let mut buttons = row().gap_1();
        for (cap, key, label, panel) in [
            (FLEET_CAPABILITY, "fleet-open", "Run on…", Panel::Fleet),
            (
                EVIDENCE_BOARD_CAPABILITY,
                "evidence-open",
                "Evidence",
                Panel::Evidence,
            ),
        ] {
            if s.has_capability(id, cap) {
                buttons = buttons.child(toolbar_button(
                    p,
                    key,
                    label,
                    true,
                    cx.listener(move |a, _, _, cx| {
                        a.review_change(
                            |store, id| {
                                let b = &mut store.review_tools_mut(id).boards;
                                b.candidate = None;
                                b.evidence = None;
                                b.panel = Some(panel);
                                store.refresh_board(id)
                            },
                            cx,
                        )
                    }),
                ))
            }
        }
        Some(buttons)
    }
    fn send_fleet(&mut self, op: FleetAction, cx: &mut Context<Self>) {
        self.review_change(|s, id| s.fleet_command(id, op), cx)
    }
    pub(in crate::views) fn board_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let s = self.store.as_ref()?;
        let owner = s.selected()?;
        let b = &s.review_tools(owner)?.boards;
        let panel = b.panel?;
        let p = Palette::get(cx);
        let mut body = page_column().max_w(px(1000.)).gap_3().child(
            row()
                .justify_between()
                .child(
                    col().gap_1().child(micro_label(p, "WORKSPACE")).child(
                        div()
                            .text_size(p.text(Step::Display))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(if panel == Panel::Fleet {
                                "OX Fleet"
                            } else {
                                "Evidence Board"
                            }),
                    ),
                )
                .child(
                    row()
                        .gap_2()
                        .child(button(
                            p,
                            "board-refresh",
                            "Refresh",
                            false,
                            true,
                            cx.listener(|a, _, _, cx| {
                                a.review_change(|s, id| s.refresh_board(id), cx)
                            }),
                        ))
                        .child(button(
                            p,
                            "board-close",
                            "Close",
                            false,
                            true,
                            cx.listener(|a, _, _, cx| {
                                a.review_change(
                                    |s, id| s.review_tools_mut(id).boards.panel = None,
                                    cx,
                                )
                            }),
                        )),
                ),
        );
        if let Some(err) = &b.error {
            body = body.child(small(p, err.clone()).text_color(rgb(p.error)))
        }
        if panel == Panel::Evidence
            && let Some(label) = b.candidate_label()
        {
            body = body.child(
                row()
                    .gap_3()
                    .child(button(
                        p,
                        "back-fleet",
                        "Back to Fleet",
                        false,
                        true,
                        cx.listener(|a, _, _, cx| a.review_change(|s, id| s.back_to_fleet(id), cx)),
                    ))
                    .child(label),
            );
        }
        if panel == Panel::Evidence {
            body = body.child(small(
                p,
                "Advisory only. Evidence never blocks sending, pushing or applying changes.",
            ));
            if let Some(board) = &b.evidence {
                body = body.child(micro_label(
                    p,
                    format!(
                        "HOST-EXECUTED FACTS    /    {}",
                        board
                            .snapshot_fingerprint
                            .chars()
                            .take(12)
                            .collect::<String>()
                    ),
                ));
                if board.facts.is_empty() {
                    body = body.child(small(p, "No host results recorded for this checkout."))
                }
                for (i, f) in board.facts.iter().rev().enumerate() {
                    let (ink, label) = if f.stale {
                        (p.warning, "STALE")
                    } else if f.exit_code == 0 {
                        (p.success, "PASSED")
                    } else {
                        (p.error, "FAILED")
                    };
                    body =
                        body.child(
                            card(p)
                                .child(row().gap_3().child(status_badge(p, ink, label)).child(
                                    small(
                                        p,
                                        format!(
                                            "{}{}    /    exit {}",
                                            f.host_id,
                                            f.duration_label(),
                                            f.exit_code
                                        ),
                                    ),
                                ))
                                .child(selectable::text(
                                    ("fact", i),
                                    f.command.clone(),
                                    Surface::Review.order(i, 0),
                                    [],
                                ))
                                .when(f.passed.is_some() || f.failed.is_some(), |c| {
                                    c.child(small(p, f.counts()))
                                }),
                        )
                }
                body = body.child(micro_label(p, "MODEL CLAIMS"));
                if board.claims.is_empty() {
                    body = body.child(small(p, "No verification claims yet."))
                }
                for (i, c) in board.claims.iter().rev().enumerate() {
                    let ink = match c.status {
                        ClaimStatus::VerifiedByFact => p.success,
                        ClaimStatus::Contradicted => p.error,
                        _ => p.warning,
                    };
                    body = body.child(
                        col()
                            .gap_2()
                            .py_2()
                            .border_b_1()
                            .border_color(rgb(p.line))
                            .child(
                                row()
                                    .gap_3()
                                    .child(status_badge(p, ink, c.status.label()))
                                    .child(small(p, c.route.label())),
                            )
                            .child(selectable::text(
                                ("claim", i),
                                c.statement.clone(),
                                Surface::Review.order(board.facts.len() + i, 0),
                                [],
                            )),
                    )
                }
            }
        } else {
            let editor = self
                .review
                .fleet_input
                .entry(owner.into())
                .or_insert_with(|| {
                    field(
                        s.draft(Some(owner)),
                        "Prompt or steering message",
                        false,
                        window,
                        cx,
                    )
                })
                .clone();
            let mut launcher = card(p).child(input(&editor));
            let mut bar = row().flex_wrap().gap_2().child(button(
                p,
                "pick-targets",
                format!("Targets ({})", b.targets.len()),
                false,
                true,
                cx.listener(|a, _, _, cx| {
                    a.review_change(
                        |s, id| {
                            let b = &mut s.review_tools_mut(id).boards;
                            b.picking = !b.picking
                        },
                        cx,
                    )
                }),
            ));
            for (key, label, kind) in [
                ("fan-out", "Fan out", FleetKind::FanOut),
                (
                    "explore",
                    "Explore alternatives",
                    FleetKind::ParallelFutures,
                ),
            ] {
                let editor = editor.clone();
                let targets = b.targets.clone();
                bar = bar.child(button(
                    p,
                    key,
                    label,
                    false,
                    targets.len() >= 2,
                    cx.listener(move |a, _, _, cx| {
                        a.send_fleet(
                            FleetAction::Start {
                                kind,
                                prompt: editor.read(cx).value().to_string(),
                                targets: targets.clone(),
                            },
                            cx,
                        )
                    }),
                ))
            }
            launcher = launcher.child(bar);
            if b.picking || b.runs.is_empty() {
                let mut opts = row().flex_wrap().gap_2();
                for (i, (label, target)) in b
                    .choices(s.review_choices(owner, s.review_routes().to_vec()))
                    .into_iter()
                    .enumerate()
                {
                    opts = opts.child(choice_button(
                        p,
                        ("target", i),
                        label,
                        b.targets.contains(&target),
                        true,
                        cx.listener(move |a, _, _, cx| {
                            a.review_change(
                                |s, id| s.review_tools_mut(id).boards.toggle(target.clone()),
                                cx,
                            )
                        }),
                    ))
                }
                launcher = launcher
                    .child(small(
                        p,
                        "Choose at least two targets. Workers start with workspace access.",
                    ))
                    .child(opts);
            }
            body = body.child(launcher);
            if b.runs.len() > 1 {
                let mut history = div().flex().flex_wrap().gap_2();
                for (i, r) in b.runs.iter().enumerate() {
                    let id = r.id.clone();
                    let label = format!(
                        "#{}  {}",
                        b.runs.len() - i,
                        r.prompt.chars().take(18).collect::<String>()
                    );
                    history = history.child(choice_button(
                        p,
                        ("run", i),
                        label,
                        b.run() == Some(r),
                        true,
                        cx.listener(move |a, _, _, cx| {
                            a.review_change(
                                |s, owner| s.review_tools_mut(owner).boards.switch_run(id.clone()),
                                cx,
                            )
                        }),
                    ));
                }
                body = body.child(history)
            }
            if let Some(r) = b.run() {
                body = body.child(
                    row()
                        .gap_3()
                        .child(micro_label(p, "EXECUTION TREE"))
                        .child(div().min_w_0().truncate().child(r.prompt.clone())),
                );
                let mut comparison = row().items_start().flex_wrap().gap_3();
                for (i, n) in r.nodes.iter().enumerate() {
                    let (ink, label) = match n.status {
                        FleetStatus::Completed => (p.success, "COMPLETED"),
                        FleetStatus::Running => (p.accent, "RUNNING"),
                        FleetStatus::WaitingForOperator => (p.warning, "NEEDS YOU"),
                        FleetStatus::Failed => (p.error, "FAILED"),
                        FleetStatus::Cancelled => (p.muted, "CANCELLED"),
                        FleetStatus::Queued => (p.muted, "QUEUED"),
                    };
                    let mut line = row()
                        .flex_wrap()
                        .gap_2()
                        .pl_3()
                        .border_l_2()
                        .border_color(rgb(ink))
                        .child(status_badge(p, ink, label))
                        .child(div().child(n.label.clone()))
                        .child(small(
                            p,
                            format!("{}   /   {:.1} s", n.host, n.elapsed_ms as f64 / 1000.),
                        ))
                        .child(div().flex_1());
                    let id = n.id.clone();
                    line = line.child(button(
                        p,
                        ("inspect", i),
                        "Inspect",
                        false,
                        true,
                        cx.listener(move |a, _, _, cx| {
                            a.review_change(
                                |s, id_owner| {
                                    s.review_tools_mut(id_owner).boards.select(id.clone())
                                },
                                cx,
                            )
                        }),
                    ));
                    if let (Some(session), Some(path)) = (&n.worker_session_id, &n.worktree_path)
                        && n.host == "parent"
                    {
                        let dest = crate::views::host::ParentLink {
                            project: path.clone(),
                            route: Some(n.route.clone()),
                            id: session.clone(),
                            title: Some(n.label.clone()),
                        };
                        line = line.child(button(
                            p,
                            ("take", i),
                            "Take over",
                            false,
                            true,
                            cx.listener(move |_, _, _, cx| {
                                cx.emit(super::super::OpenThread(dest.clone()))
                            }),
                        ))
                    }
                    if n.status.active() {
                        let (run, node, ed) = (r.id.clone(), n.id.clone(), editor.clone());
                        line = line.child(button(
                            p,
                            ("steer", i),
                            "Steer",
                            false,
                            true,
                            cx.listener(move |a, _, _, cx| {
                                a.send_fleet(
                                    FleetAction::Steer {
                                        run: run.clone(),
                                        node: node.clone(),
                                        text: ed.read(cx).value().to_string(),
                                    },
                                    cx,
                                )
                            }),
                        ));
                        let op = FleetAction::Cancel {
                            run: r.id.clone(),
                            node: n.id.clone(),
                        };
                        line = line.child(button(
                            p,
                            ("cancel", i),
                            "Cancel",
                            false,
                            true,
                            cx.listener(move |a, _, _, cx| a.send_fleet(op.clone(), cx)),
                        ))
                    }
                    body = body.child(line);
                    if n.host != "parent"
                        && let Some(worker) = s
                            .session_mark(owner, "linked_workers")
                            .map(ox_desk_core::origin::linked_worker_roster)
                            .unwrap_or_default()
                            .iter()
                            .find(|w| w.job.to_string() == n.id)
                    {
                        body = body.child(self.linked_worker_result(worker, p, cx));
                    }
                    let selected = b.selected_node() == Some(n);
                    let id = n.id.clone();
                    let (run_id, node_id) = (r.id.clone(), n.id.clone());
                    comparison = comparison.child(
                        card(p)
                            .flex_1()
                            .min_w(px(224.))
                            .when(selected, |v| v.border_color(rgb(p.accent)))
                            .child(choice_button(
                                p,
                                ("candidate", i),
                                n.label.clone(),
                                selected,
                                true,
                                cx.listener(move |a, _, _, cx| {
                                    a.review_change(
                                        |s, owner| {
                                            let b = &mut s.review_tools_mut(owner).boards;
                                            b.select(id.clone());
                                            b.picking = false
                                        },
                                        cx,
                                    )
                                }),
                            ))
                            .child(small(
                                p,
                                format!(
                                    "{} / {}",
                                    n.host,
                                    n.model.as_deref().unwrap_or("Default model")
                                ),
                            ))
                            .child(if let Some(d) = &n.diff_stats {
                                row()
                                    .gap_2()
                                    .child(format!("{} files", d.files_changed))
                                    .child(
                                        div()
                                            .text_color(rgb(p.success))
                                            .child(format!("+{}", d.insertions)),
                                    )
                                    .child(
                                        div()
                                            .text_color(rgb(p.error))
                                            .child(format!("-{}", d.deletions)),
                                    )
                            } else {
                                row().child("Awaiting diff")
                            })
                            .child(button(
                                p,
                                ("candidate-evidence", i),
                                format!("Evidence  {}", n.verification()),
                                false,
                                n.host == "parent" && n.worker_session_id.is_some(),
                                cx.listener(move |a, _, _, cx| {
                                    a.review_change(
                                        |s, id| {
                                            s.candidate_evidence(
                                                id,
                                                run_id.clone(),
                                                node_id.clone(),
                                            )
                                        },
                                        cx,
                                    )
                                }),
                            ))
                            .child(small(
                                p,
                                n.review_note
                                    .clone()
                                    .or(n.error.clone())
                                    .unwrap_or_else(|| n.summary.clone()),
                            )),
                    )
                }
                body = body
                    .child(micro_label(
                        p,
                        if r.kind == FleetKind::ParallelFutures {
                            "PARALLEL FUTURES    /    COMPARISON"
                        } else {
                            "WORKER RESULTS"
                        },
                    ))
                    .child(comparison);
                if let Some(n) = b.selected_node() {
                    let op = FleetAction::Apply {
                        run: r.id.clone(),
                        node: n.id.clone(),
                        files: vec![],
                    };
                    body = body
                        .child(
                            row()
                                .gap_2()
                                .child(button(
                                    p,
                                    "winner",
                                    "Apply winner",
                                    true,
                                    n.status == FleetStatus::Completed
                                        && r.winner_node_id.is_none(),
                                    cx.listener(move |a, _, _, cx| a.send_fleet(op.clone(), cx)),
                                ))
                                .child(small(p, n.label.clone())),
                        )
                        .child(micro_label(p, "CHERRY-PICK"));
                    let mut files = row().flex_wrap().gap_2();
                    for (i, path) in n.diff_stats.iter().flat_map(|d| &d.files).enumerate() {
                        let path = path.clone();
                        files = files.child(choice_button(
                            p,
                            ("pick-file", i),
                            path.clone(),
                            b.paths.contains(&path),
                            true,
                            cx.listener(move |a, _, _, cx| {
                                a.review_change(
                                    |s, id| s.review_tools_mut(id).boards.toggle_path(&path),
                                    cx,
                                )
                            }),
                        ));
                    }
                    if !b.paths.is_empty() {
                        let op = FleetAction::Apply {
                            run: r.id.clone(),
                            node: n.id.clone(),
                            files: b.paths.iter().cloned().collect(),
                        };
                        files = files.child(button(
                            p,
                            "pick-selected",
                            "Cherry-pick selected",
                            false,
                            n.status == FleetStatus::Completed && r.winner_node_id.is_none(),
                            cx.listener(move |a, _, _, cx| a.send_fleet(op.clone(), cx)),
                        ));
                    }
                    body = body.child(files)
                }
            }
        }
        Some(
            col()
                .id("board-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(body)
                .into_any_element(),
        )
    }
}
