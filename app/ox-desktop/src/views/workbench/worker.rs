//! A worker session says what it is: its job number, the access ceiling it was
//! launched under, who pays and which model answered, and the session that started it. A parent says how many of its
//! workers are still running.
use super::{OpenThread, Workbench};
use crate::appearance::Palette;
use crate::appearance::Step;
use crate::views::host::{ParentLink, WorkerRow};
use crate::views::worker_sheet::OpenWorkerHosts;
use crate::{activity, col, kit::button, row};
use gpui::{prelude::FluentBuilder, *};
use ox_desk_core::host_protocol::{Scope, SessionOutcome};
use ox_desk_core::{
    origin::{LinkedWorkerSummary, linked_worker_roster},
    worker_roster,
};

impl Workbench {
    /// The recorded parent of an open worker or native subagent. The launch stamp
    /// carries the parent's exact scope, so a worker in a review checkout can
    /// return to the conversation that started it even in another project.
    fn parent_link(&self, id: &str, cx: &App) -> Option<ParentLink> {
        let store = self.store.as_ref()?;
        let index = self.workers.read(cx);
        let identity = (self.project.clone(), (&self.route).into(), id.to_owned());
        let origin = store.origin(id).or_else(|| index.origins.get(&identity));
        if let Some(origin) = origin {
            return ParentLink::navigable(origin, index.parents.get(&identity));
        }
        if let Some(link) = index.parents.get(&identity) {
            return link.title.is_some().then(|| link.clone());
        }
        let parent_id = store.catalog_row(id)?.parent_thread_id.as_deref()?;
        let parent = store
            .catalog_row(parent_id)
            .filter(|row| row.cwd == self.project)?;
        Some(ParentLink {
            project: self.project.clone(),
            route: Some(store.thread_route(Some(parent_id))),
            id: parent_id.to_owned(),
            title: Some(parent.title().to_owned()),
        })
    }

    /// The subordinate banner under the title of an open worker or native subagent:
    /// an unmistakable "← Back to lead" button, role chip, and execution metadata.
    pub(super) fn worker_crumb(&self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let store = self.store.as_ref()?;
        let id = store.selected()?;
        let index = self.workers.read(cx);
        let identity = (self.project.clone(), (&self.route).into(), id.to_owned());
        let recorded = store.origin(id).or_else(|| index.origins.get(&identity));
        if recorded.is_some_and(|origin| {
            origin.relation == ox_desk_core::origin::Relation::Handoff || origin.handoff.is_some()
        }) {
            return None;
        }
        let origin = recorded;
        let row_ref = store.catalog_row(id);
        let worker = row_ref.is_some_and(|row| row.worker);
        let is_subagent = row_ref.is_some_and(|row| row.parent_thread_id.is_some());
        if origin.is_none() && !worker && !is_subagent && !index.parents.contains_key(&identity) {
            return None;
        }
        let parent = origin
            .is_none_or(|o| o.linked.is_none())
            .then(|| self.parent_link(id, cx))
            .flatten();
        let linked_lead = origin.and_then(|o| o.linked.as_ref()).map(|lead| {
            self.workspace
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .and_then(|workspace| workspace.read(cx).linked_worker_lead(lead, cx))
                .unwrap_or_else(|| ("Lead on another host".into(), None))
        });
        let lead_missing = parent.is_none() && linked_lead.is_none();
        let parent_label = parent.as_ref().map(|parent| {
            let name = parent
                .title
                .clone()
                .unwrap_or_else(|| "Lead conversation".into());
            let elsewhere = parent.project != self.project;
            let leaf = parent
                .project
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            if elsewhere {
                format!("← Back to lead · {name} ({leaf})")
            } else {
                format!("← Back to lead · {name}")
            }
        });
        let parent_path = parent
            .as_ref()
            .map(|parent| parent.project.to_string_lossy().into_owned());
        let role_badge = if let Some(origin) = origin {
            if self.host_caption.is_some() {
                format!("WORKER #{}", origin.job_id)
            } else {
                let host = self
                    .link
                    .remote()
                    .map_or("this computer", |host| host.name.as_str());
                format!("WORKER #{} · {host}", origin.job_id)
            }
        } else if worker {
            "WORKER".into()
        } else {
            "SUBAGENT".into()
        };
        let ceiling =
            origin.map(|origin| format!("Ceiling {}", origin.ceiling.label(origin.runtime)));
        let checkout = self.project.display().to_string();
        // Who pays and the model that answered; "(pending)" until the runtime confirms it.
        let model = origin.map(|origin| {
            store
                .session_mark(id, "worker_model")
                .and_then(ox_desk_core::origin::model_line)
                .unwrap_or_else(|| origin.route.label())
        });
        Some(
            row()
                .flex_wrap()
                .gap_2()
                .items_center()
                .mt_1()
                .px_2()
                .py_1()
                .bg(rgb(p.panel))
                .border_1()
                .border_color(rgb(p.line))
                .border_l_2()
                .border_color(rgb(p.accent))
                .rounded(px(crate::kit::CONTROL_RADIUS))
                .text_size(p.text(Step::Meta))
                .text_color(rgb(p.fg))
                .child(
                    div()
                        .px_1()
                        .py(px(1.))
                        .rounded(px(crate::kit::CONTROL_RADIUS))
                        .bg(rgb(crate::appearance::mix(p.panel, p.accent, 18)))
                        .font_family(crate::appearance::LABEL_FONT)
                        .text_size(p.text(Step::Label))
                        .text_color(rgb(p.accent))
                        .child(role_badge),
                )
                .when_some(linked_lead, |line, (label, destination)| {
                    if let Some(destination) = destination {
                        let workspace = self.workspace.clone();
                        line.child(crate::kit::toolbar_button(
                            p,
                            "linked-worker-lead",
                            format!("← {label}"),
                            true,
                            move |_, window, cx| {
                                if let Some(workspace) =
                                    workspace.as_ref().and_then(WeakEntity::upgrade)
                                {
                                    workspace.update(cx, |s, cx| {
                                        s.open_destination(&destination, window, cx)
                                    });
                                }
                            },
                        ))
                    } else {
                        line.child(crate::small(p, label))
                    }
                })
                .when_some(
                    parent.zip(parent_label).zip(parent_path),
                    |line, ((parent, label), path)| {
                        line.child(
                            crate::kit::toolbar_button(
                                p,
                                "worker-parent",
                                label,
                                true,
                                cx.listener(move |_, _, _, cx| cx.emit(OpenThread(parent.clone()))),
                            )
                            .tooltip(format!("Return to lead in {path}")),
                        )
                    },
                )
                .when(lead_missing, |line| {
                    line.child(crate::small(p, "Lead unavailable"))
                })
                .when_some(ceiling, |line, ceiling| {
                    line.child(crate::small(p, ceiling))
                })
                .when_some(model, |line, model| line.child(crate::small(p, model)))
                .when(origin.is_some(), |line| {
                    line.child(crate::small(p, format!("Checkout {checkout}")))
                })
                .into_any_element(),
        )
    }

    /// "2 workers running" under the parent's activity line, linking to the first one.
    /// Workers running under a thread, at any depth.
    pub(super) fn running_workers(&self, id: &str, cx: &App) -> usize {
        self.workers
            .read(cx)
            .trees
            .get(&(self.project.clone(), (&self.route).into(), id.to_owned()))
            .map_or(0, |tree| tree.running)
    }
    /// Open the Workers panel of `id`, the thread being selected.
    pub(in crate::views) fn show_worker_results(&mut self, id: String, cx: &mut Context<Self>) {
        self.worker_results_open = Some(id);
        self.worker_history = None;
        cx.notify();
    }
    pub(super) fn workers_line(&self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let store = self.store.as_ref()?;
        let id = store.selected()?;
        let scope = Scope {
            project: self.project.clone(),
            route: self.route.clone(),
        };
        let owner = id.to_owned();
        let workers = self
            .workers
            .read(cx)
            .results
            .get(&(scope, owner.clone()))
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut linked = store
            .session_mark(id, "linked_workers")
            .map(linked_worker_roster)
            .unwrap_or_default();
        let is_open = self.worker_results_open.as_deref() == Some(id);
        let index = self.workers.read(cx);
        let native_results = index
            .native_results
            .get(&(self.project.clone(), (&self.route).into(), owner.clone()))
            .map(Vec::as_slice)
            .unwrap_or_default();
        let is_untracked_subagent = |row: &&ox_desk_core::store::ThreadRow| {
            row.parent_thread_id.as_deref() == Some(id)
                && !index.origins.contains_key(&(
                    self.project.clone(),
                    (&self.route).into(),
                    row.id.clone(),
                ))
                && !workers
                    .iter()
                    .any(|w| w.target.project == self.project && w.target.id == row.id)
        };
        // Count native children when closed without building rows for the panel.
        let mut subagents = Vec::new();
        let native = store
            .threads()
            .iter()
            .filter(is_untracked_subagent)
            .map(|row| {
                let waiting = store
                    .asks()
                    .iter()
                    .any(|ask| ask.thread.as_deref() == Some(row.id.as_str()));
                let active = waiting
                    || store
                        .transcript(&row.id)
                        .is_some_and(|t| t.active_turn().is_some())
                    || row.status.as_ref().is_some_and(|s| s.kind == "active");
                if is_open {
                    subagents.push(WorkerRow {
                        target: ParentLink {
                            project: self.project.clone(),
                            route: Some(self.route.clone()),
                            id: row.id.clone(),
                            title: Some(row.title().to_owned()),
                        },
                        status: if waiting {
                            "Needs you"
                        } else if active {
                            "Running"
                        } else {
                            "Subagent"
                        },
                        active,
                        billing: self.route.label(),
                        access: "Subagent".into(),
                        model: row.model.clone(),
                    });
                }
                active
            });
        let indexed = workers.iter().chain(native_results);
        let counts = worker_roster::Counts::from_activity(
            native.chain(indexed.clone().map(|w| w.active)).chain(
                linked
                    .iter()
                    .map(|w| worker_roster::linked_active(&w.status)),
            ),
        );
        if counts.total() > 0 {
            let history = self.worker_history.unwrap_or(counts.active == 0);
            let mut header = row().gap_1().flex_wrap().child(button(
                p,
                "worker-results-toggle",
                if is_open {
                    "Workers ▾".to_owned()
                } else {
                    format!("{} ▸", counts.label())
                },
                false,
                true,
                cx.listener(move |s, _, _, cx| {
                    s.worker_results_open = (!is_open).then(|| owner.clone());
                    s.worker_history = (!is_open).then_some(counts.active == 0);
                    cx.notify();
                }),
            ));
            if !is_open {
                return Some(header.into_any_element());
            }
            for (past, id, label) in [
                (
                    false,
                    "worker-results-active",
                    format!("Active · {}", counts.active),
                ),
                (
                    true,
                    "worker-results-history",
                    format!("History · {}", counts.history),
                ),
            ] {
                header = header.child(crate::kit::choice_button(
                    p,
                    id,
                    label,
                    history == past,
                    true,
                    cx.listener(move |s, _, _, cx| {
                        s.worker_history = Some(past);
                        cx.notify();
                    }),
                ));
            }
            let mut list = col()
                .id(if history {
                    "worker-history"
                } else {
                    "worker-results"
                })
                .max_h(px(190.))
                .overflow_y_scroll()
                .p_2()
                .gap_1()
                .bg(rgb(p.panel))
                .border_1()
                .border_color(rgb(p.line));
            if (history && counts.history == 0) || (!history && counts.active == 0) {
                list = list.child(crate::small(
                    p,
                    if history {
                        "No past workers"
                    } else {
                        "No active workers"
                    },
                ));
            }
            let mut visible: Vec<_> = indexed
                .chain(&subagents)
                .filter(|worker| worker.active != history)
                .collect();
            if !history {
                visible.sort_by_cached_key(|worker| {
                    let target = &worker.target;
                    (
                        target.id.clone(),
                        target.project.clone(),
                        worker.billing.clone(),
                    )
                });
            }
            for worker in visible {
                list = list.child(Self::worker_result(worker, p, cx));
            }
            linked.retain(|w| worker_roster::linked_active(&w.status) != history);
            for worker in worker_roster::by_host(&mut linked).into_iter().flatten() {
                list = list.child(self.linked_worker_result(worker, p, cx));
            }
            return Some(col().gap_1().child(header).child(list).into_any_element());
        }
        if store.is_host_client()
            && self.route.runtime.supports_workers()
            && store.origin(id).is_none()
            && store.draft(Some(id)).is_empty()
            && store
                .transcript(id)
                .is_some_and(|transcript| transcript.active_turn().is_none())
            && store
                .last_result(id)
                .is_some_and(|res| res.outcome == SessionOutcome::Completed)
        {
            return Some(row().child(button(
                p,
                "worker-review-starter",
                "Ask for a second opinion",
                false,
                true,
                cx.listener(move |s, _, _, cx| {
                    if let Some(store) = s.store.as_mut()
                        && store.selected() == Some(owner.as_str())
                        && store.draft(Some(&owner)).is_empty()
                    {
                        store.edit(Some(&owner), "Ask one independent read-only worker to review the result so far. Summarize its findings here.".into());
                        s.focus_editor_for = Some(Some(owner.clone()));
                        cx.notify();
                    }
                }),
            )).into_any_element());
        }
        let tree = self.workers.read(cx).trees.get(&(
            self.project.clone(),
            (&self.route).into(),
            id.to_owned(),
        ))?;
        if tree.running == 0 {
            return None;
        }
        let label = match tree.running {
            1 => "1 worker running".to_owned(),
            n => format!("{n} workers running"),
        };
        let first = tree.first_running.clone();
        Some(
            row()
                .id("workers-running")
                .gap_2()
                .py_1()
                .cursor_pointer()
                .child(activity::still(activity::Scene::Worker, p, 0))
                .child(crate::small(p, label))
                .when_some(first, |line, first| {
                    line.on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(OpenThread(first.clone()))),
                    )
                })
                .into_any_element(),
        )
    }

    pub(super) fn worker_result(worker: &WorkerRow, p: Palette, cx: &Context<Self>) -> AnyElement {
        let target = worker.target.clone();
        let title = target
            .title
            .clone()
            .unwrap_or_else(|| "Worker session".into());
        let mut meta = format!(
            "{} · {} · {} ceiling",
            worker.status, worker.billing, worker.access
        );
        if let Some(model) = &worker.model {
            meta.push_str(&format!(" · {model}"));
        }
        col()
            .gap_1()
            .child(row().child(button(
                p,
                SharedString::from(format!(
                    "worker-result-{:?}-{:?}-{}",
                    target.project, target.route, target.id
                )),
                title,
                false,
                true,
                cx.listener(move |_, _, _, cx| cx.emit(OpenThread(target.clone()))),
            )))
            .child(crate::small(p, meta))
            .into_any_element()
    }

    pub(super) fn linked_worker_result(
        &self,
        worker: &LinkedWorkerSummary,
        p: Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let workspace = self.workspace.clone();
        let destination = worker.target.as_ref().and_then(|target| {
            workspace.as_ref()?.upgrade()?.read(cx).linked_session(
                &worker.host,
                &target.scope,
                &target.session,
                cx,
            )
        });
        let mut meta = format!("{} · {}", worker.status_label(), worker.route.label());
        if let Some(ceiling) = worker.ceiling {
            meta.push_str(&format!(
                " · {} ceiling",
                ceiling.label(worker.route.runtime)
            ));
        }
        if let Some(model) = &worker.actual_model {
            meta.push_str(&format!(" · {model}"));
        }
        let label = match worker
            .title
            .as_deref()
            .filter(|title| !title.trim().is_empty())
        {
            Some(title) => format!("{title} on {}", worker.name),
            None => format!("Worker #{} on {}", worker.job, worker.name),
        };
        col()
            .gap_1()
            .child(row().child(button(
                p,
                SharedString::from(format!(
                    "linked-worker-result-{}-{}",
                    worker.host, worker.job
                )),
                label,
                false,
                true,
                cx.listener(move |_, _, window, cx| {
                    if let Some((workspace, destination)) = workspace
                        .as_ref()
                        .and_then(WeakEntity::upgrade)
                        .zip(destination.as_ref())
                    {
                        workspace.update(cx, |s, cx| s.open_destination(destination, window, cx));
                    } else {
                        cx.emit(OpenWorkerHosts);
                    }
                }),
            )))
            .child(crate::small(p, meta))
            .into_any_element()
    }
}
