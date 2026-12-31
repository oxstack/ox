//! Desktop's host-owned routine library and editor.
mod editor;
mod tools;
use crate::{
    appearance::{Palette, Step},
    kit::{button, choice_button, col, danger_button, micro_label, row, small},
    platform::HostLink,
};
use editor::{Draft, default_access};
use gpui::{prelude::*, *};
use gpui_component::{ActiveTheme, Root, WindowExt};
use ox_desk_core::{
    host_protocol::{Project, Scope},
    routines::{
        RoutineDefinition, RoutineRequest, RoutineResponse, RoutineRoute, RoutineRun,
        RoutineSchedule, RoutineStatus,
    },
    store::{Route, ThreadRow},
};
use std::{collections::BTreeMap, rc::Rc, time::Duration};

pub(crate) struct Target {
    pub link: HostLink,
    pub name: String,
    pub project: Option<Project>,
    pub projects: Vec<Project>,
    pub routes: Vec<Route>,
    pub current_route: Route,
    pub routine_gates: bool,
}

type CachedThread = Box<dyn Fn(&Scope, &str, &App) -> Option<ThreadRow>>;
type OpenThread = Rc<dyn Fn(Scope, ThreadRow, &mut App)>;

pub(crate) fn open(
    target: Target,
    cached_thread: impl Fn(&Scope, &str, &App) -> Option<ThreadRow> + 'static,
    open_thread: impl Fn(Scope, ThreadRow, &mut App) + 'static,
    cx: &mut App,
) -> Result<(), String> {
    let title = target.project.as_ref().map_or_else(
        || "Routines".to_owned(),
        |p| format!("{} · Routines", p.name),
    );
    let bounds = Bounds::centered(None, size(px(1024.), px(720.)), cx);
    cx.open_window(
        crate::chrome::window_options(
            title,
            bounds,
            Some(size(px(680.), px(440.))),
            Some("dev.ox.desktop"),
        ),
        move |w, cx| {
            crate::appearance::observe_window(w);
            crate::chrome::observe_window(w);
            let view = cx.new(|cx| {
                let mut view = Library {
                    target,
                    cached_thread: Box::new(cached_thread),
                    open_thread: Rc::new(open_thread),
                    definitions: Vec::new(),
                    runs: Vec::new(),
                    history: None,
                    history_epoch: 0,
                    next: BTreeMap::new(),
                    selected: None,
                    expanded_output: None,
                    draft: None,
                    emit_form: None,
                    webhook_form: None,
                    conflict: None,
                    busy: false,
                    request_epoch: 0,
                    error: None,
                    refreshed_at: None,
                    owner_online: false,
                    show_archived: false,
                    notice: None,
                };
                view.refresh(w, cx);
                view.watch(w, cx);
                view
            });
            cx.new(|cx| Root::new(view, w, cx))
        },
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

enum ResultKind {
    Refresh,
    Changed { close_editor: bool },
    Preview(RoutineSchedule),
    Emit,
    Webhook(&'static str),
}

struct Library {
    target: Target,
    cached_thread: CachedThread,
    open_thread: OpenThread,
    definitions: Vec<RoutineDefinition>,
    runs: Vec<RoutineRun>,
    history: Option<(String, Vec<RoutineRun>)>,
    history_epoch: u64,
    next: BTreeMap<String, i64>,
    selected: Option<String>,
    expanded_output: Option<String>,
    draft: Option<Draft>,
    emit_form: Option<tools::EmitForm>,
    webhook_form: Option<tools::WebhookForm>,
    conflict: Option<RoutineDefinition>,
    busy: bool,
    request_epoch: u64,
    error: Option<String>,
    notice: Option<String>,
    refreshed_at: Option<i64>,
    owner_online: bool,
    show_archived: bool,
}

impl Library {
    fn list_request(&self) -> RoutineRequest {
        RoutineRequest::List {
            project: self
                .target
                .project
                .as_ref()
                .map(|project| project.id.clone()),
        }
    }

    fn refresh(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.request(self.list_request(), ResultKind::Refresh, w, cx);
    }

    fn watch(&self, w: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(w, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(8)).await;
                let Ok(poll) = this.update_in(cx, |s, w, _| {
                    (w.is_window_active()
                        && !s.busy
                        && s.draft.is_none()
                        && s.emit_form.is_none()
                        && s.webhook_form.is_none())
                    .then(|| (s.target.link.clone(), s.list_request(), s.request_epoch))
                }) else {
                    return;
                };
                let Some((link, request, epoch)) = poll else {
                    continue;
                };
                let listing = cx
                    .background_executor()
                    .spawn(async move { link.routine(request) })
                    .await;
                if this
                    .update_in(cx, |s, w, cx| {
                        if s.request_epoch == epoch
                            && !s.busy
                            && s.draft.is_none()
                            && s.emit_form.is_none()
                            && s.webhook_form.is_none()
                        {
                            let online =
                                listing.as_ref().is_ok_and(|reply| !reply.owner.is_empty());
                            s.owner_online = online;
                            if let Ok(listing) = listing
                                && online
                                && listing.error.is_none()
                            {
                                s.refreshed_at = Some(listing.refreshed_at);
                                s.take_listing(listing);
                                s.refresh_history(w, cx);
                            }
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();
    }

    fn request(
        &mut self,
        request: RoutineRequest,
        kind: ResultKind,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.request_epoch = self.request_epoch.wrapping_add(1);
        self.error = None;
        self.notice = None;
        let link = self.target.link.clone();
        let list = self.list_request();
        let changed = matches!(&kind, ResultKind::Changed { .. } | ResultKind::Emit);
        let task = cx.background_spawn(async move {
            let reply = link.routine(request)?;
            let listing = if changed && reply.error.is_none() {
                Some(link.routine(list))
            } else {
                None
            };
            Ok::<_, std::io::Error>((reply, listing))
        });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.busy = false;
                match result {
                    Ok((reply, listing)) => {
                        s.owner_online = !reply.owner.is_empty();
                        if s.owner_online {
                            s.refreshed_at = Some(reply.refreshed_at);
                        }
                        if let Some(error) = reply.error {
                            s.error = Some(error);
                            if let Some(draft) = &s.draft {
                                s.conflict = reply.definitions.into_iter().find(|definition| {
                                    definition.id == draft.base.id
                                        && definition.revision != draft.base.revision
                                });
                            } else {
                                for fresh in reply.definitions {
                                    if let Some(held) =
                                        s.definitions.iter_mut().find(|d| d.id == fresh.id)
                                    {
                                        *held = fresh;
                                    }
                                }
                            }
                        } else {
                            match kind {
                                ResultKind::Refresh => {
                                    s.take_listing(reply);
                                    s.refresh_history(w, cx);
                                }
                                ResultKind::Changed { close_editor } => {
                                    if close_editor {
                                        s.selected =
                                            reply.definitions.first().map(|d| d.id.clone());
                                        s.draft = None;
                                        s.conflict = None;
                                        s.notice = Some("Saved on the owning host.".into());
                                    }
                                    if let Some(result) = listing {
                                        match result {
                                            Ok(list) if list.error.is_none() => {
                                                s.take_listing(list);
                                                s.refresh_history(w, cx);
                                            }
                                            Ok(list) => {
                                                s.owner_online = !list.owner.is_empty();
                                                s.error = list.error;
                                            }
                                            Err(error) => {
                                                s.owner_online = false;
                                                s.error = Some(error.to_string());
                                            }
                                        }
                                    }
                                }
                                ResultKind::Preview(schedule) => {
                                    if let Some(draft) = &mut s.draft {
                                        draft.preview = Some((schedule, reply.next));
                                    }
                                }
                                ResultKind::Emit => {
                                    s.emit_form = None;
                                    s.notice = Some(if reply.runs.is_empty() {
                                        "Event emitted (no routines matched).".into()
                                    } else {
                                        format!(
                                            "Event emitted · {} run(s) queued.",
                                            reply.runs.len()
                                        )
                                    });
                                    if let Some(result) = listing {
                                        match result {
                                            Ok(list) if list.error.is_none() => {
                                                s.take_listing(list);
                                                s.refresh_history(w, cx);
                                            }
                                            Ok(list) => {
                                                s.owner_online = !list.owner.is_empty();
                                                s.error = list.error;
                                            }
                                            Err(error) => {
                                                s.owner_online = false;
                                                s.error = Some(error.to_string());
                                            }
                                        }
                                    }
                                }
                                ResultKind::Webhook(message) => {
                                    s.webhook_form = None;
                                    s.notice = Some(message.into());
                                }
                            }
                        }
                    }
                    Err(error) => {
                        s.owner_online = false;
                        s.error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn refresh_history(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else {
            self.history = None;
            return;
        };
        self.history_epoch = self.history_epoch.wrapping_add(1);
        let epoch = self.history_epoch;
        let request = RoutineRequest::Get {
            routine: id.clone(),
        };
        let link = self.target.link.clone();
        let task = cx.background_spawn(async move { link.routine(request) });
        cx.spawn_in(w, async move |this, cx| {
            let reply = task.await;
            let _ = this.update_in(cx, |s, _, cx| {
                if s.selected.as_ref() == Some(&id)
                    && s.history_epoch == epoch
                    && let Ok(reply) = reply
                    && reply.error.is_none()
                {
                    s.history = Some((id, reply.runs));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn take_listing(&mut self, listing: RoutineResponse) {
        self.definitions = listing.definitions;
        self.runs = listing.runs;
        self.next = listing.next_by_routine;
        if !self.selected.as_ref().is_some_and(|id| {
            self.definitions
                .iter()
                .any(|d| &d.id == id && (!d.archived || self.show_archived))
        }) {
            self.selected = self.sorted().first().map(|d| d.id.clone());
        }
    }

    fn edit(&mut self, definition: RoutineDefinition, w: &mut Window, cx: &mut Context<Self>) {
        self.conflict = None;
        self.error = None;
        self.notice = None;
        let draft = Draft::new(definition, w, cx);
        draft.focus(w, cx);
        self.draft = Some(draft);
        cx.notify();
    }

    fn save(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &self.draft else { return };
        match draft.read(cx) {
            Ok(definition) => self.request(
                RoutineRequest::Save {
                    definition: Box::new(definition),
                },
                ResultKind::Changed { close_editor: true },
                w,
                cx,
            ),
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }

    fn preview(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &mut self.draft else { return };
        draft.preview = None;
        match draft.schedule(cx) {
            Ok(Some(schedule)) => self.request(
                RoutineRequest::Preview {
                    schedule: schedule.clone(),
                },
                ResultKind::Preview(schedule),
                w,
                cx,
            ),
            Ok(None) => cx.notify(),
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }

    fn sorted(&self) -> Vec<&RoutineDefinition> {
        let mut visible: Vec<_> = self
            .definitions
            .iter()
            .filter(|definition| !definition.archived || self.show_archived)
            .collect();
        visible.sort_by_key(|definition| {
            let urgency = if definition.archived {
                2
            } else {
                self.latest(&definition.id).map_or(2, run_priority)
            };
            (
                urgency,
                definition.archived,
                definition.title.to_lowercase(),
            )
        });
        visible
    }

    fn scope(&self, definition: &RoutineDefinition) -> String {
        if let Some(project) = &definition.project {
            return self
                .target
                .projects
                .iter()
                .find(|p| &p.id == project)
                .map_or_else(|| "Project".into(), |p| p.name.clone());
        }
        definition
            .folder
            .as_ref()
            .map_or_else(|| "Host-wide".into(), |p| p.display().to_string())
    }
}

fn datetime(timestamp: i64) -> String {
    chrono::DateTime::from_timestamp(timestamp, 0)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%b %-d, %Y · %H:%M %Z")
                .to_string()
        })
        .unwrap_or_else(|| "Unknown time".into())
}

fn label(p: Palette, title: &str, body: impl IntoElement) -> Div {
    col()
        .gap_1()
        .child(micro_label(p, title.to_uppercase()))
        .child(body)
}

fn status_label(status: RoutineStatus) -> &'static str {
    match status {
        RoutineStatus::Queued => "Queued",
        RoutineStatus::Starting => "Starting",
        RoutineStatus::Running => "Running",
        RoutineStatus::Waiting => "Needs you",
        RoutineStatus::Completed => "Completed",
        RoutineStatus::SkippedByGate => "Skipped by gate",
        RoutineStatus::Failed => "Failed",
        RoutineStatus::Cancelled => "Cancelled",
        RoutineStatus::Interrupted => "Interrupted",
    }
}

fn status_color(p: Palette, status: RoutineStatus) -> u32 {
    match status {
        RoutineStatus::Waiting => p.warning,
        RoutineStatus::Running | RoutineStatus::Completed => p.success,
        RoutineStatus::Failed | RoutineStatus::Interrupted => p.error,
        _ => p.muted,
    }
}

fn run_priority(run: &RoutineRun) -> u8 {
    match run.status {
        RoutineStatus::Waiting => 0,
        RoutineStatus::Failed | RoutineStatus::Interrupted => 1,
        _ => 2,
    }
}

impl Library {
    fn create(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let route = std::iter::once(&self.target.current_route)
            .chain(&self.target.routes)
            .find(|route| editor::supports_routine(route))
            .cloned()
            .unwrap_or(Route::CODEX_SUBSCRIPTION);
        self.edit(
            RoutineDefinition {
                steps: vec![],
                id: String::new(),
                revision: 0,
                title: String::new(),
                instructions: String::new(),
                enabled: true,
                archived: false,
                owner: String::new(),
                project: self.target.project.as_ref().map(|p| p.id.clone()),
                folder: self
                    .target
                    .project
                    .as_ref()
                    .and_then(|p| p.folders.first())
                    .cloned(),
                checkout: ox_desk_core::routines::RoutineCheckout::Folder,
                gate_command: None,
                gate_timeout_seconds: None,
                gate_authorized_by: None,
                schedule: None,
                event: None,
                primary: RoutineRoute {
                    access: default_access(&route),
                    route,
                    model: None,
                },
                backup: None,
                continuing: false,
                updated_at: 0,
                updated_by: String::new(),
            },
            w,
            cx,
        );
    }

    fn latest(&self, id: &str) -> Option<&RoutineRun> {
        self.runs
            .iter()
            .filter(|run| run.routine == id)
            .min_by_key(|run| {
                (
                    run.status != RoutineStatus::Waiting,
                    std::cmp::Reverse(run.scheduled_at),
                )
            })
    }

    fn list(&self, p: Palette, compact: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = col()
            .id("routine-list")
            .when(compact, |list| list.w_full().max_h(px(164.)).border_b_1())
            .when(!compact, |list| list.w(px(252.)).h_full().border_r_1())
            .border_color(rgb(p.line))
            .flex_shrink_0()
            .overflow_y_scroll()
            .gap_2()
            .p_3()
            .bg(rgb(p.nav));
        let definitions = self.sorted();
        if definitions.is_empty() {
            let copy = if self.busy && self.refreshed_at.is_none() {
                "Loading routines…"
            } else if !self.owner_online {
                "The owner could not be reached."
            } else {
                "No routines in this scope."
            };
            list = list.child(small(p, copy));
        }
        for definition in definitions {
            let id = definition.id.clone();
            let selected = self.selected.as_ref() == Some(&id);
            let latest = self.latest(&id);
            let schedule = self
                .next
                .get(&id)
                .map(|time| format!("Next · {}", datetime(*time)));
            let state = if definition.archived {
                "Archived"
            } else if !definition.enabled {
                "Paused"
            } else {
                latest.map_or("Ready", |run| status_label(run.status))
            };
            let status = latest
                .filter(|_| definition.enabled && !definition.archived)
                .map_or(p.muted, |run| status_color(p, run.status));
            list = list.child(
                crate::kit::nav_row(
                    SharedString::from(format!("routine-row-{}", id)),
                    format!("{} · {state}", definition.title),
                    if schedule.is_some() { 100. } else { 80. },
                    true,
                    cx.listener(move |s, _, w, cx| {
                        s.selected = Some(id.clone());
                        s.error = None;
                        s.notice = None;
                        if s.owner_online {
                            s.refresh_history(w, cx);
                        }
                        cx.notify();
                    }),
                )
                .when(selected, |d| d.bg(rgb(p.raised)))
                .child(
                    col()
                        .w_full()
                        .min_w_0()
                        .gap_1()
                        .child(
                            row()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(definition.title.clone()),
                                )
                                .child(small(p, state).flex_shrink_0().text_color(rgb(status))),
                        )
                        .child(small(p, self.scope(definition)).truncate())
                        .child(small(p, definition.trigger()).truncate())
                        .when_some(schedule, |row, next| row.child(small(p, next).truncate())),
                ),
            );
        }
        list.child(row().child(choice_button(
            p,
            "routine-archive-filter",
            "Show archived",
            self.show_archived,
            !self.busy,
            cx.listener(|s, _, w, cx| {
                s.show_archived = !s.show_archived;
                if !s.show_archived
                    && s.selected
                        .as_ref()
                        .is_some_and(|id| s.definitions.iter().any(|d| d.id == *id && d.archived))
                {
                    s.selected = s.sorted().first().map(|d| d.id.clone());
                    if s.owner_online {
                        s.refresh_history(w, cx);
                    }
                }
                cx.notify();
            }),
        )))
    }

    fn detail(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let pane = col()
            .id("routine-detail")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .p_4();
        let mut detail = crate::preferences::layout::measure().gap_4();
        let Some(definition) = self.selected.as_ref().and_then(|id| {
            self.definitions
                .iter()
                .find(|definition| &definition.id == id)
        }) else {
            return pane
                .child(detail.child(small(p, "Select a routine to see its schedule and runs.")));
        };
        let id = definition.id.clone();
        let edit = definition.clone();
        let mut paused = definition.clone();
        paused.enabled = !paused.enabled;
        let mut archive = definition.clone();
        archive.archived = !archive.archived;
        let can_edit = !self.busy && self.owner_online;
        detail = detail
            .child(
                col()
                    .gap_1()
                    .child(small(p, self.scope(definition)))
                    .child(
                        div()
                            .text_size(p.text(Step::Display))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(definition.title.clone()),
                    )
                    .child(small(p, definition.trigger()))
                    .children(
                        definition
                            .pipeline(self.latest(&definition.id))
                            .into_iter()
                            .map(|(s, status)| {
                                row()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(crate::kit::status_badge(
                                        p,
                                        status_color(p, status),
                                        status_label(status),
                                    ))
                                    .child(small(p, s))
                            }),
                    )
                    .when_some(self.next.get(&definition.id), |header, time| {
                        header.child(small(p, format!("Next run · {}", datetime(*time))))
                    })
                    .when_some(self.latest(&definition.id), |header, run| {
                        header.child(
                            small(p, format!("Last run · {}", status_label(run.status)))
                                .text_color(rgb(status_color(p, run.status))),
                        )
                    }),
            )
            .child(
                row()
                    .flex_wrap()
                    .gap_2()
                    .child(button(
                        p,
                        "routine-run",
                        "Run now",
                        true,
                        can_edit && !definition.archived,
                        cx.listener(move |s, _, w, cx| {
                            s.request(
                                RoutineRequest::Run {
                                    routine: id.clone(),
                                },
                                ResultKind::Changed {
                                    close_editor: false,
                                },
                                w,
                                cx,
                            );
                        }),
                    ))
                    .child(button(
                        p,
                        "routine-edit",
                        "Edit",
                        false,
                        can_edit,
                        cx.listener(move |s, _, w, cx| s.edit(edit.clone(), w, cx)),
                    ))
                    .child(button(
                        p,
                        "routine-pause",
                        if definition.enabled {
                            "Pause"
                        } else {
                            "Resume"
                        },
                        false,
                        can_edit && !definition.archived,
                        cx.listener(move |s, _, w, cx| {
                            s.request(
                                RoutineRequest::Save {
                                    definition: Box::new(paused.clone()),
                                },
                                ResultKind::Changed {
                                    close_editor: false,
                                },
                                w,
                                cx,
                            );
                        }),
                    ))
                    .child(button(
                        p,
                        "routine-archive",
                        if definition.archived {
                            "Restore"
                        } else {
                            "Archive"
                        },
                        false,
                        can_edit,
                        cx.listener(move |s, _, w, cx| {
                            s.request(
                                RoutineRequest::Save {
                                    definition: Box::new(archive.clone()),
                                },
                                ResultKind::Changed {
                                    close_editor: false,
                                },
                                w,
                                cx,
                            );
                        }),
                    )),
            )
            .child(label(
                p,
                "Instruction",
                div()
                    .whitespace_normal()
                    .child(definition.instructions.clone()),
            ))
            .child(
                row()
                    .gap_4()
                    .flex_wrap()
                    .child(label(
                        p,
                        "Agent",
                        div().child(route_label(&definition.primary)),
                    ))
                    .when_some(definition.backup.as_ref(), |row, backup| {
                        row.child(label(p, "Backup", div().child(route_label(backup))))
                    })
                    .child(label(
                        p,
                        "Thread",
                        div().child(if definition.continuing {
                            "Continuing"
                        } else {
                            "Fresh for each run"
                        }),
                    ))
                    .child(label(
                        p,
                        "Checkout",
                        div().child(
                            if definition.checkout
                                == ox_desk_core::routines::RoutineCheckout::Worktree
                            {
                                "Isolated worktree per run"
                            } else {
                                "Working folder"
                            },
                        ),
                    )),
            )
            .when_some(definition.folder.as_ref(), |panel, folder| {
                panel.child(label(
                    p,
                    "Working folder",
                    div().child(folder.display().to_string()),
                ))
            })
            .when_some(definition.gate_command.as_ref(), |panel, gate| {
                panel
                    .child(label(
                        p,
                        "Gate command",
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(gate.clone()),
                    ))
                    .when_some(definition.gate_timeout_seconds, |panel, secs| {
                        panel.child(label(
                            p,
                            "Gate timeout",
                            div().child(if secs == 0 {
                                "No limit".to_owned()
                            } else {
                                format!("{secs}s")
                            }),
                        ))
                    })
            })
            .when(!definition.updated_by.is_empty(), |panel| {
                panel.child(small(
                    p,
                    format!(
                        "Revision {} · Edited by {} · {}",
                        definition.revision,
                        definition.updated_by,
                        datetime(definition.updated_at)
                    ),
                ))
            });

        let runs = self
            .history
            .as_ref()
            .filter(|(id, _)| id == &definition.id)
            .map_or(&self.runs, |(_, history)| history);
        let mut runs: Vec<_> = runs
            .iter()
            .filter(|run| run.routine == definition.id)
            .collect();
        runs.sort_by_key(|run| (run_priority(run), std::cmp::Reverse(run.scheduled_at)));
        let mut history = col().gap_3().child(micro_label(p, "RUN HISTORY"));
        if runs.is_empty() {
            history = history.child(small(
                p,
                "Runs will appear here after a trigger or Run now.",
            ));
        }
        for run in runs {
            history = history.child(self.run(p, run, definition, cx));
        }
        pane.child(detail.child(history))
    }

    fn open_run_thread(
        &mut self,
        scope: Scope,
        thread: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        if let Some(row) = (self.cached_thread)(&scope, &thread, cx) {
            (self.open_thread)(scope, row, cx);
            return;
        }
        let link = self.target.link.clone();
        let lookup = cx.background_spawn(async move {
            let (rows, errors) = link.discover_rows(true)?;
            let row = rows
                .into_iter()
                .find(|(origin, row)| origin == &scope && row.id == thread)
                .map(|(_, row)| row)
                .ok_or_else(|| {
                    std::io::Error::other(errors.into_iter().next().unwrap_or_else(|| {
                        "The run thread is unavailable on this host in its saved project and route."
                            .into()
                    }))
                })?;
            Ok::<_, std::io::Error>((scope, row))
        });
        cx.spawn_in(w, async move |this, cx| {
            let result = lookup.await;
            let _ = this.update_in(cx, |s, _, cx| match result {
                Ok((scope, row)) => (s.open_thread)(scope, row, cx),
                Err(error) => {
                    s.error = Some(error.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn run(
        &self,
        p: Palette,
        run: &RoutineRun,
        definition: &RoutineDefinition,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut card = col()
            .gap_2()
            .py_2()
            .border_t_1()
            .border_color(rgb(p.line))
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(status_color(p, run.status)))
                            .child(status_label(run.status)),
                    )
                    .child(small(p, datetime(run.scheduled_at)))
                    .child(small(p, format!("Revision {}", run.revision)))
                    .when_some(run.gate_exit_code, |r, code| {
                        r.child(small(p, format!("Gate exit {code}")))
                    }),
            );
        if let Some(error) = &run.error {
            let err_color = if run.status == RoutineStatus::SkippedByGate {
                p.muted
            } else {
                p.error
            };
            card = card.child(small(p, error.clone()).text_color(rgb(err_color)));
        }
        if let Some(run_folder) = &run.folder
            && Some(run_folder) != definition.folder.as_ref()
        {
            card = card.child(small(p, format!("Worktree · {}", run_folder.display())));
        }
        if let Some(event) = &run.event {
            card = card.child(small(
                p,
                format!("Event · {} / {}", event.source, event.name),
            ));
        }
        let mut actions = row().flex_wrap().gap_2();
        let folder = run.folder.as_ref().or(definition.folder.as_ref());
        if let Some(folder) = folder {
            for (index, attempt) in run.attempts.iter().enumerate() {
                let route = attempt.route.route.clone();
                let label = format!("Attempt {} · {}", index + 1, route_label(&attempt.route));
                let label = attempt
                    .actual_model
                    .as_ref()
                    .map_or(label.clone(), |model| format!("{label} · {model}"));
                let mut attempt_row = row().gap_2().flex_wrap().child(small(p, label));
                if let Some(reason) = &attempt.reason {
                    attempt_row = attempt_row.child(small(p, reason.clone()));
                }
                if let Some(thread) = &attempt.thread
                    && run.thread.as_ref() != Some(thread)
                {
                    let scope = Scope {
                        project: folder.clone(),
                        route,
                    };
                    let thread = thread.clone();
                    attempt_row = attempt_row.child(button(
                        p,
                        SharedString::from(format!("routine-attempt-thread-{}", attempt.dispatch)),
                        "Open attempt thread",
                        false,
                        true,
                        cx.listener(move |s, _, w, cx| {
                            s.open_run_thread(scope.clone(), thread.clone(), w, cx);
                        }),
                    ));
                }
                card = card.child(attempt_row);
            }
            let scope = Scope {
                project: folder.clone(),
                route: run
                    .attempts
                    .last()
                    .map_or(&definition.primary.route, |attempt| &attempt.route.route)
                    .clone(),
            };
            for (thread, id_prefix, label) in [
                (&run.thread, "routine-thread", "Open run thread"),
                (
                    &run.previous_thread,
                    "routine-earlier-lead",
                    "Open earlier lead",
                ),
            ] {
                if let Some(thread) = thread {
                    let scope = scope.clone();
                    let thread = thread.clone();
                    actions = actions.child(button(
                        p,
                        SharedString::from(format!("{id_prefix}-{}", run.id)),
                        label,
                        false,
                        true,
                        cx.listener(move |s, _, w, cx| {
                            s.open_run_thread(scope.clone(), thread.clone(), w, cx);
                        }),
                    ));
                }
            }
        }
        if let Some(output) = &run.output {
            let id = run.id.clone();
            let expanded = self.expanded_output.as_ref() == Some(&id);
            actions = actions.child(choice_button(
                p,
                SharedString::from(format!("routine-output-{id}")),
                if expanded {
                    "Hide output"
                } else {
                    "Show output"
                },
                expanded,
                true,
                cx.listener(move |s, _, _, cx| {
                    s.expanded_output =
                        (s.expanded_output.as_ref() != Some(&id)).then(|| id.clone());
                    cx.notify();
                }),
            ));
            if expanded {
                card = card.child(label(p, "Run output", div().child(output.clone())));
            }
        }
        if run.can_recover {
            let id = run.id.clone();
            card = card.child(small(
                p,
                "Review the previous attempt and any outstanding actions before resuming.",
            ));
            actions = actions.child(button(
                p,
                SharedString::from(format!("recover-routine-run-{id}")),
                "Resume on backup",
                false,
                !self.busy && self.owner_online,
                cx.listener(move |s, _, w, cx| {
                    s.request(
                        RoutineRequest::Recover { run: id.clone() },
                        ResultKind::Changed {
                            close_editor: false,
                        },
                        w,
                        cx,
                    );
                }),
            ));
        }
        if !run.status.terminal() {
            let id = run.id.clone();
            actions = actions.child(danger_button(
                p,
                SharedString::from(format!("cancel-routine-run-{}", id)),
                "Cancel run",
                !self.busy && self.owner_online,
                cx.listener(move |s, _, w, cx| {
                    s.request(
                        RoutineRequest::Cancel { run: id.clone() },
                        ResultKind::Changed {
                            close_editor: false,
                        },
                        w,
                        cx,
                    );
                }),
            ));
        }
        card.child(actions)
    }
}

fn route_label(agent: &RoutineRoute) -> String {
    let route = agent.route.label();
    agent
        .model
        .as_ref()
        .map_or(route.clone(), |model| format!("{route} · {model}"))
}

impl Render for Library {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::platform::layout_probe::begin_frame(w, "routines", || {
            serde_json::json!({
                "editing": self.draft.is_some(),
                "owner_online": self.owner_online,
                "preview_count": self.draft.as_ref().and_then(|draft| draft.preview.as_ref())
                    .map_or(0, |(_, times)| times.len()),
                "selected": self.selected,
                "error": self.error,
            })
        });
        let p = Palette::get(cx);
        let scope = self.target.project.as_ref().map_or_else(
            || "Routines".to_owned(),
            |project| format!("{} · Routines", project.name),
        );
        let online = if self.owner_online {
            "Connected"
        } else if self.busy && self.refreshed_at.is_none() {
            "Connecting"
        } else {
            "Offline"
        };
        let owner = format!("{} · {online}", self.target.name);
        let host = self.refreshed_at.map_or(owner.clone(), |time| {
            format!("{owner} · Last refreshed {}", datetime(time))
        });
        let mut screen = col()
            .size_full()
            .min_h_0()
            .bg(rgb(p.bg))
            .text_color(rgb(p.fg))
            .on_key_down(cx.listener(|s, event: &KeyDownEvent, w, cx| {
                if event.keystroke.key != "escape"
                    || event.keystroke.modifiers != Modifiers::default()
                    || w.has_focused_input(cx)
                    || s.busy
                {
                    return;
                }
                if s.draft.is_some() {
                    s.draft = None;
                    s.conflict = None;
                    s.error = None;
                    cx.notify();
                } else if s.emit_form.is_some() || s.webhook_form.is_some() {
                    s.emit_form = None;
                    s.webhook_form = None;
                    s.error = None;
                    cx.notify();
                } else {
                    w.remove_window();
                }
            }))
            .child(crate::chrome::secondary_titlebar(
                p,
                "routine-window",
                scope,
                None,
                w,
                cx,
            ));
        if let Some(error) = &self.error {
            screen = screen.child(crate::kit::banner_tone_dismiss(
                p,
                "routine-error",
                "routine-error-dismiss",
                p.error,
                error.clone(),
                cx.listener(|s, _, _, cx| {
                    s.error = None;
                    cx.notify();
                }),
            ));
        }
        if let Some(notice) = &self.notice {
            screen = screen.child(crate::kit::banner_tone_dismiss(
                p,
                "routine-notice",
                "routine-notice-dismiss",
                p.success,
                notice.clone(),
                cx.listener(|s, _, _, cx| {
                    s.notice = None;
                    cx.notify();
                }),
            ));
        }
        if let Some(draft) = &self.draft {
            return screen.child(self.editor(draft, p, cx));
        }
        if let Some(form) = &self.emit_form {
            return screen.child(self.render_emit_panel(form, p, cx));
        }
        if let Some(form) = &self.webhook_form {
            return screen.child(self.render_webhook_panel(form, p, cx));
        }
        let compact = w.viewport_size().width < px(780.);
        screen
            .child(
                row()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .flex_wrap()
                    .child(small(p, host).flex_1().min_w_0())
                    .child(button(
                        p,
                        "emit-routine-event",
                        "Emit event",
                        false,
                        !self.busy && self.owner_online,
                        cx.listener(|s, _, w, cx| s.open_emit_form(w, cx)),
                    ))
                    .child(button(
                        p,
                        "github-webhook-routines",
                        "GitHub webhook",
                        false,
                        !self.busy && self.owner_online,
                        cx.listener(|s, _, w, cx| s.open_webhook_form(w, cx)),
                    ))
                    .child(button(
                        p,
                        "refresh-routines",
                        if self.busy { "Working…" } else { "Refresh" },
                        false,
                        !self.busy,
                        cx.listener(|s, _, w, cx| s.refresh(w, cx)),
                    ))
                    .child(button(
                        p,
                        "new-routine",
                        "New routine",
                        self.selected.is_none(),
                        !self.busy && self.owner_online,
                        cx.listener(|s, _, w, cx| s.create(w, cx)),
                    )),
            )
            .child(
                div()
                    .flex()
                    .when(compact, |split| split.flex_col())
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.list(p, compact, cx))
                    .child(self.detail(p, cx)),
            )
    }
}
