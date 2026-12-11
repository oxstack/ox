use super::{Mobile, Screen, button, column, projects_view::Field, scroll};
use crate::arcade::{self, Palette, Tone};
use gpui::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder, rgb,
};
use gpui_component::{
    Disableable as _, Selectable as _,
    input::{Textarea, TextareaState},
};
use ox_desk_core::{host_protocol::Scope, routines::*};
use ox_host_web::client;
use serde_json::json;
use std::{io, time::Duration};

mod editor;
mod tools;
use editor::Draft;
use tools::{EmitForm, WebhookForm};

#[derive(Default, PartialEq, Eq)]
enum Page {
    #[default]
    List,
    Routine(String),
    Run {
        routine: String,
        run: String,
    },
    Edit {
        routine: Option<String>,
    },
    Emit,
    Webhook,
}

enum Outcome {
    List,
    Detail,
    Save,
    Update,
    Run,
    Recover,
    Cancel,
    Preview,
    Emit,
    WebhookConfigure,
    WebhookDisable,
}

#[derive(Default)]
pub(super) struct Routines {
    from_hosts: bool,
    page: Page,
    project: Option<String>,
    overview: Option<RoutineResponse>,
    show_archived: bool,
    owner_unavailable: bool,
    detail: Option<RoutineResponse>,
    draft: Option<Draft>,
    emit_form: Option<EmitForm>,
    webhook_form: Option<WebhookForm>,
    preview: Vec<i64>,
    preview_for: Option<RoutineSchedule>,
    error: Option<String>,
    notice: Option<&'static str>,
    generation: u64,
    request_read_only: bool,
    request: Option<Task<()>>,
    poll: Option<Task<()>>,
}

impl Routines {
    pub(super) fn title(&self) -> &'static str {
        match self.page {
            Page::List => "Routines",
            Page::Routine(_) => "Routine",
            Page::Run { .. } => "Routine run",
            Page::Edit { routine: None } => "New routine",
            Page::Edit { .. } => "Edit routine",
            Page::Emit => "Emit event",
            Page::Webhook => "GitHub webhook",
        }
    }

    pub(super) fn destination(&self) -> Screen {
        if self.from_hosts {
            Screen::Hosts
        } else if self.project.is_some() {
            Screen::Project
        } else {
            Screen::Projects
        }
    }
}

fn actions() -> gpui::Div {
    div().flex().flex_wrap().items_center().gap_2()
}

fn label(text: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(text.into())
}

fn note(text: impl Into<gpui::SharedString>, palette: Palette) -> gpui::Div {
    div()
        .text_sm()
        .text_color(rgb(palette.muted))
        .child(text.into())
}

fn light_tap() {
    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
}

impl Mobile {
    pub(super) fn open_routines(
        &mut self,
        project: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.client.is_none() {
            return;
        }
        light_tap();
        if project != self.routines.project {
            self.routines = Routines::default();
        }
        self.routines.from_hosts = self.screen == Screen::Hosts;
        self.routines.project = project;
        self.routines.page = Page::List;
        self.routines.draft = None;
        self.routines.emit_form = None;
        self.routines.webhook_form = None;
        self.navigate(Screen::Routines, window, cx);
        self.refresh_routines(window, cx);
    }

    pub(super) fn open_routine_run(
        &mut self,
        run: Option<(String, String)>,
        from_hosts: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.routines = Routines {
            from_hosts,
            page: run.map_or(Page::List, |(routine, run)| Page::Run { routine, run }),
            ..Routines::default()
        };
        self.navigate(Screen::Routines, window, cx);
        self.refresh_routines(window, cx);
    }

    pub(super) fn leave_routines(&mut self) {
        self.routines.poll = None;
        self.routines.generation = self.routines.generation.wrapping_add(1);
        if self.routines.request_read_only {
            self.routines.request = None;
            self.routines.request_read_only = false;
        }
    }

    pub(super) fn routines_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_routine_picker(window, cx) {
            return;
        }
        window.blur(cx);
        self.leave_routines();
        self.routines.preview.clear();
        self.routines.preview_for = None;
        self.routines.error = None;
        self.routines.notice = None;
        self.routines.draft = None;
        self.routines.emit_form = None;
        self.routines.webhook_form = None;
        match &self.routines.page {
            Page::List => {
                self.navigate(self.routines.destination(), window, cx);
            }
            Page::Routine(_) | Page::Edit { routine: None } | Page::Emit | Page::Webhook => {
                self.routines.page = Page::List;
                self.refresh_routines(window, cx);
            }
            Page::Run { routine, .. }
            | Page::Edit {
                routine: Some(routine),
            } => {
                self.routines.page = Page::Routine(routine.clone());
            }
        }
        cx.notify();
    }

    pub(super) fn refresh_routines(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.routines.page {
            Page::List => self.request_routine(
                RoutineRequest::List {
                    project: self.routines.project.clone(),
                },
                Outcome::List,
                window,
                cx,
            ),
            Page::Routine(routine) | Page::Run { routine, .. } => self.request_routine(
                RoutineRequest::Get {
                    routine: routine.clone(),
                },
                Outcome::Detail,
                window,
                cx,
            ),
            Page::Edit { .. } | Page::Emit | Page::Webhook => {}
        }
    }

    fn request_routine(
        &mut self,
        request: RoutineRequest,
        outcome: Outcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let read_only = matches!(outcome, Outcome::List | Outcome::Detail | Outcome::Preview);
        if self.routines.request.is_some() {
            if read_only && self.routines.request_read_only {
                self.routines.request = None;
                self.routines.request_read_only = false;
            } else {
                return;
            }
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let pairing = client.local_pairing_id().to_owned();
        self.routines.generation = self.routines.generation.wrapping_add(1);
        let generation = self.routines.generation;
        self.routines.request_read_only = read_only;
        self.routines.poll = None;
        self.routines.error = None;
        if !matches!(outcome, Outcome::Detail) {
            self.routines.notice = None;
        }
        let task = cx.background_spawn(async move {
            client::runtime()?.block_on(async {
                let reply = client
                    .settings(json!({"action": "routine", "request": request}))
                    .await?;
                serde_json::from_value::<RoutineResponse>(reply).map_err(io::Error::other)
            })
        });
        self.routines.request = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |app, window, cx| {
                if app
                    .client
                    .as_ref()
                    .is_none_or(|client| client.local_pairing_id() != pairing)
                {
                    return;
                }
                if app.routines.generation != generation {
                    if !read_only {
                        app.routines.request = None;
                        app.routines.request_read_only = false;
                        if app.screen == Screen::Routines {
                            match result {
                                Ok(_) => {
                                    if matches!(
                                        app.routines.page,
                                        Page::List | Page::Routine(_) | Page::Run { .. }
                                    ) {
                                        app.refresh_routines(window, cx);
                                    }
                                }
                                Err(error) => {
                                    app.routines.error = Some(error.to_string());
                                }
                            }
                            cx.notify();
                        }
                    }
                    return;
                }
                app.routines.request = None;
                app.routines.request_read_only = false;
                match result {
                    Ok(reply) => {
                        app.routines.owner_unavailable = reply.refreshed_at == 0;
                        app.receive_routines(reply, outcome, window, cx);
                        app.poll_routine_run(window, cx);
                    }
                    Err(error) => {
                        app.routines.owner_unavailable = true;
                        app.routines.error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn receive_routines(
        &mut self,
        reply: RoutineResponse,
        outcome: Outcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = &mut self.routines;
        state.error = reply.error.clone();
        let succeeded = state.error.is_none();
        match outcome {
            Outcome::List => {
                if succeeded {
                    state.overview = Some(reply);
                }
            }
            Outcome::Detail => {
                if succeeded {
                    state.detail = Some(reply);
                }
            }
            Outcome::Preview => {
                state.preview = reply.next;
            }
            Outcome::Emit => {
                if succeeded {
                    state.emit_form = None;
                    state.page = Page::List;
                    self.refresh_routines(window, cx);
                    self.routines.notice = Some("Event emitted on the host");
                }
            }
            Outcome::WebhookConfigure | Outcome::WebhookDisable => {
                if succeeded {
                    state.notice = Some(match outcome {
                        Outcome::WebhookConfigure => "GitHub webhook configured",
                        _ => "GitHub webhook disabled",
                    });
                    state.webhook_form = None;
                    state.page = Page::List;
                }
            }
            Outcome::Save => {
                if succeeded {
                    state.notice = Some("Saved on the host");
                    state.draft = None;
                    if let Some(definition) = reply.definitions.first()
                        && matches!(state.page, Page::Edit { .. })
                    {
                        state.page = Page::Routine(definition.id.clone());
                    }
                }
                if !reply.definitions.is_empty() {
                    state.detail = Some(reply);
                }
            }
            Outcome::Update | Outcome::Run | Outcome::Recover | Outcome::Cancel => {
                if succeeded {
                    state.notice = Some(match outcome {
                        Outcome::Update => "Saved on the host",
                        Outcome::Run => "Run requested",
                        Outcome::Recover => "Backup requested",
                        _ => "Cancellation requested",
                    });
                }
                let launched = match (&outcome, &state.page) {
                    (Outcome::Run, Page::Routine(routine)) => {
                        reply.runs.iter().find(|entry| &entry.routine == routine)
                    }
                    (Outcome::Recover, Page::Run { run, .. }) => reply
                        .runs
                        .iter()
                        .find(|entry| entry.recovered_from.as_ref() == Some(run)),
                    _ => None,
                };
                if succeeded && let Some(run) = launched {
                    state.page = Page::Run {
                        routine: run.routine.clone(),
                        run: run.id.clone(),
                    };
                }
                if !reply.definitions.is_empty() || !reply.runs.is_empty() {
                    state.detail = Some(reply);
                } else if succeeded {
                    self.refresh_routines(window, cx);
                }
            }
        }
    }

    fn poll_routine_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Page::Run { run, .. } = &self.routines.page else {
            return;
        };
        let advancing = self
            .routines
            .detail
            .as_ref()
            .and_then(|reply| reply.runs.iter().find(|entry| &entry.id == run))
            .is_some_and(|entry| {
                matches!(
                    entry.status,
                    RoutineStatus::Queued | RoutineStatus::Starting | RoutineStatus::Running
                )
            });
        if self.screen != Screen::Routines || self.routines.error.is_some() || !advancing {
            return;
        }
        let pause = cx.background_executor().timer(Duration::from_secs(3));
        self.routines.poll = Some(cx.spawn_in(window, async move |view, cx| {
            pause.await;
            let _ = view.update_in(cx, |app, window, cx| {
                if app.screen == Screen::Routines
                    && matches!(app.routines.page, Page::Run { .. })
                    && window.is_window_active()
                {
                    app.refresh_routines(window, cx);
                }
            });
        }));
    }

    pub(super) fn routines_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let state = &self.routines;
        let mut body = match &state.page {
            Page::List => self.routine_list(palette, cx),
            Page::Routine(id) => self.routine_detail(id, palette, cx),
            Page::Run { routine, run } => self.routine_run(routine, run, palette, cx),
            Page::Edit { .. } => self.routine_editor(palette, cx),
            Page::Emit => self.routine_emit_screen(palette, cx),
            Page::Webhook => self.routine_webhook_screen(palette, cx),
        };
        let mut header = column();
        if let Some(error) = &state.error {
            header = header.child(arcade::banner_dismiss(
                palette,
                Tone::Warning,
                "ROUTINES",
                error.clone(),
                "dismiss-routines-error",
                cx.listener(|app, _, _, cx| {
                    app.routines.error = None;
                    cx.notify();
                }),
                cx,
            ));
        }
        if state.owner_unavailable
            && state.page != Page::List
            && let Some(reply) = &state.detail
        {
            header = header.child(note(
                format!("Last seen {}", format_time(reply.refreshed_at)),
                palette,
            ));
        }
        if let Some(notice) = state.notice {
            header = header.child(arcade::banner_dismiss(
                palette,
                Tone::Success,
                "ROUTINES",
                notice,
                "dismiss-routines-notice",
                cx.listener(|app, _, _, cx| {
                    app.routines.notice = None;
                    cx.notify();
                }),
                cx,
            ));
        }
        // Keep the editor and history on screen while their requests are in flight.
        if state.request.is_some() {
            header = header.child(note("Contacting the host…", palette));
        }
        body = body.pb_2();
        let id = match state.page {
            Page::List => "routine-list-scroll",
            Page::Routine(_) => "routine-detail-scroll",
            Page::Run { .. } => "routine-run-scroll",
            Page::Edit { .. } => "routine-editor-scroll",
            Page::Emit => "routine-emit-scroll",
            Page::Webhook => "routine-webhook-scroll",
        };
        scroll(id).child(header).child(body)
    }

    fn routine_list(&self, palette: Palette, cx: &mut Context<Self>) -> gpui::Div {
        let state = &self.routines;
        let reply = state.overview.as_ref();
        let busy = state.request.is_some();
        let scope = state.project.as_deref().map_or("All projects", |id| {
            self.find_project(id)
                .map_or(id, |project| project.name.as_str())
        });
        let mut view = column().child(
            arcade::card(palette)
                .child(label(scope))
                .when_some(reply, |card, reply| {
                    let owner = self.directory.host_name.as_deref().unwrap_or(&reply.owner);
                    let (tone, status) = if state.owner_unavailable {
                        (Tone::Warning, "Owner unavailable")
                    } else {
                        (Tone::Success, "Owner online")
                    };
                    card.child(
                        actions()
                            .justify_between()
                            .child(note(format!("Owner · {owner}"), palette).min_w_0())
                            .child(arcade::status_pill(palette, tone, status, cx)),
                    )
                    .child(note(
                        format!("Last refreshed {}", format_time(reply.refreshed_at)),
                        palette,
                    ))
                })
                .child(
                    actions()
                        .child(
                            arcade::primary_keycap(button("add-routine", "New routine"), palette)
                                .disabled(busy || reply.is_none())
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.edit_routine(None, window, cx);
                                })),
                        )
                        .child(
                            button("emit-routine-event", "Emit event")
                                .disabled(busy || reply.is_none())
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.open_routine_emit(window, cx);
                                })),
                        )
                        .child(
                            button("github-webhook-routines", "GitHub webhook")
                                .disabled(busy || reply.is_none())
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.open_routine_webhook(window, cx);
                                })),
                        )
                        .child(
                            button("refresh-routines", "Refresh")
                                .disabled(busy)
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.refresh_routines(window, cx);
                                })),
                        ),
                ),
        );
        if let Some(reply) = reply {
            if state.show_archived
                || reply
                    .definitions
                    .iter()
                    .any(|definition| definition.archived)
            {
                view = view.child(
                    actions().children(
                        [(false, "Current"), (true, "Archived")]
                            .into_iter()
                            .enumerate()
                            .map(|(index, (archived, label))| {
                                button(("routine-list-filter", index), label)
                                    .selected(state.show_archived == archived)
                                    .toggled(state.show_archived == archived)
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        app.routines.show_archived = archived;
                                        cx.notify();
                                    }))
                            }),
                    ),
                );
            }
            let mut definitions: Vec<_> = reply
                .definitions
                .iter()
                .filter(|definition| definition.archived == state.show_archived)
                .collect();
            definitions.sort_by_key(|definition| {
                let status = latest_run(&reply.runs, &definition.id).map(run_priority);
                (status.unwrap_or(4), !definition.enabled)
            });
            if definitions.is_empty() {
                view = view.child(arcade::card(palette).child(label("No routines yet")).child(
                    note(
                        "Give an agent an instruction and choose when it runs.",
                        palette,
                    ),
                ));
            }
            for (index, definition) in definitions.into_iter().enumerate() {
                let id = definition.id.clone();
                let run = latest_run(&reply.runs, &id);
                let (tone, status) = routine_status(definition, run);
                view = view.child(
                    arcade::tappable_card(("routine-row", index), palette, false)
                        .child(
                            actions()
                                .justify_between()
                                .child(label(definition.title.clone()).min_w_0())
                                .child(arcade::status_pill(palette, tone, status, cx)),
                        )
                        .child(note(self.routine_scope(definition), palette))
                        .child(note(
                            trigger_caption(definition, reply.next_by_routine.get(&id).copied()),
                            palette,
                        ))
                        .on_click(cx.listener(move |app, _, window, cx| {
                            if app.routines.request.is_none() {
                                light_tap();
                                app.routines.detail = None;
                                app.routines.page = Page::Routine(id.clone());
                                app.refresh_routines(window, cx);
                            }
                        })),
                );
            }
        }
        view
    }

    fn routine_scope(&self, definition: &RoutineDefinition) -> String {
        let project = definition.project.as_deref().map(|id| {
            self.find_project(id)
                .map_or(id, |project| project.name.as_str())
        });
        match (project, definition.folder.as_deref()) {
            (Some(project), Some(folder)) => format!("{project} · {}", folder.display()),
            (Some(project), None) => project.to_owned(),
            (None, Some(folder)) => folder.display().to_string(),
            (None, None) => "Host scratch folder".into(),
        }
    }

    fn routine_detail(&self, id: &str, palette: Palette, cx: &mut Context<Self>) -> gpui::Div {
        let state = &self.routines;
        let reply = state.detail.as_ref();
        let definition = reply
            .and_then(|detail| {
                detail
                    .definitions
                    .iter()
                    .find(|definition| definition.id == id)
            })
            .or_else(|| {
                state
                    .overview
                    .as_ref()?
                    .definitions
                    .iter()
                    .find(|d| d.id == id)
            });
        let busy = state.request.is_some();
        let refresh = button("refresh-routine", "Refresh")
            .disabled(busy)
            .on_click(cx.listener(|app, _, window, cx| app.refresh_routines(window, cx)));
        let Some(definition) = definition else {
            return column().child(actions().child(refresh));
        };
        let id = id.to_owned();
        let run_id = id.clone();
        let prefix = if definition.enabled {
            "Pause"
        } else {
            "Resume"
        };
        let mut toggle = definition.clone();
        toggle.enabled = !toggle.enabled;
        let mut archive = definition.clone();
        archive.archived = !archive.archived;
        if !archive.archived {
            archive.enabled = false;
        }
        let edit = definition.clone();
        let runs = reply
            .map(|detail| detail.runs.as_slice())
            .unwrap_or_default();
        let (tone, status) = routine_status(definition, latest_run(runs, &id));
        let mut view = column()
            .child(
                arcade::card(palette)
                    .child(
                        actions()
                            .justify_between()
                            .child(label(definition.title.clone()).min_w_0())
                            .child(arcade::status_pill(palette, tone, status, cx)),
                    )
                    .child(note(self.routine_scope(definition), palette))
                    .child(note(
                        trigger_caption(
                            definition,
                            reply.and_then(|reply| reply.next_by_routine.get(&id).copied()),
                        ),
                        palette,
                    ))
                    .child(note(format!("Owner · {}", definition.owner), palette))
                    .child(note(route_caption(&definition.primary), palette))
                    .when_some(definition.backup.as_ref(), |card, route| {
                        card.child(note(format!("Backup · {}", route_caption(route)), palette))
                    })
                    .child(note(
                        if definition.continuing {
                            "Continuing thread"
                        } else {
                            "Fresh thread for each run"
                        },
                        palette,
                    )),
            )
            .child(arcade::section_rule(palette, "INSTRUCTIONS", cx))
            .child(arcade::card(palette).child(definition.instructions.clone()))
            .child(
                actions()
                    .when(!definition.archived, |row| {
                        row.child(
                            arcade::primary_keycap(button("routine-run-now", "Run now"), palette)
                                .disabled(busy)
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    light_tap();
                                    app.request_routine(
                                        RoutineRequest::Run {
                                            routine: run_id.clone(),
                                        },
                                        Outcome::Run,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            button("routine-edit", "Edit")
                                .disabled(busy)
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.edit_routine(Some(edit.clone()), window, cx);
                                })),
                        )
                        .child(
                            button("routine-toggle", prefix)
                                .disabled(busy)
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.request_routine(
                                        RoutineRequest::Save {
                                            definition: Box::new(toggle.clone()),
                                        },
                                        Outcome::Update,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .child(
                        button(
                            "routine-archive",
                            if definition.archived {
                                "Restore"
                            } else {
                                "Archive"
                            },
                        )
                        .disabled(busy)
                        .on_click(cx.listener(
                            move |app, _, window, cx| {
                                app.request_routine(
                                    RoutineRequest::Save {
                                        definition: Box::new(archive.clone()),
                                    },
                                    Outcome::Update,
                                    window,
                                    cx,
                                );
                            },
                        )),
                    )
                    .child(refresh),
            )
            .child(arcade::section_rule(palette, "RUN HISTORY", cx));
        let mut runs: Vec<_> = runs.iter().filter(|run| run.routine == id).collect();
        runs.sort_by_key(|run| (run_priority(run), std::cmp::Reverse(run.scheduled_at)));
        if runs.is_empty() {
            view = view.child(note("No runs yet.", palette));
        }
        for (index, run) in runs.into_iter().enumerate() {
            let routine = id.clone();
            let id = run.id.clone();
            let (tone, status) = run_status(run);
            view = view.child(
                arcade::tappable_card(("routine-run", index), palette, false)
                    .child(
                        actions()
                            .justify_between()
                            .child(label(format_time(run.scheduled_at)))
                            .child(arcade::status_pill(palette, tone, status, cx)),
                    )
                    .on_click(cx.listener(move |app, _, window, cx| {
                        light_tap();
                        app.routines.page = Page::Run {
                            routine: routine.clone(),
                            run: id.clone(),
                        };
                        app.refresh_routines(window, cx);
                        cx.notify();
                    })),
            );
        }
        view
    }
}

pub(super) fn format_time(seconds: i64) -> String {
    // Display an unambiguous timestamp even when viewing a host in another zone.
    let timestamp = seconds as libc::time_t;
    let mut calendar = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: Both pointers refer to live values. gmtime_r initializes calendar on success.
    if unsafe { libc::gmtime_r(&timestamp, calendar.as_mut_ptr()) }.is_null() {
        return "Time unavailable".into();
    }
    // SAFETY: gmtime_r returned a nonnull value and initialized the calendar.
    let calendar = unsafe { calendar.assume_init() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02} UTC",
        calendar.tm_year + 1900,
        calendar.tm_mon + 1,
        calendar.tm_mday,
        calendar.tm_hour,
        calendar.tm_min,
    )
}

impl Mobile {
    fn routine_run(
        &self,
        routine: &str,
        id: &str,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let state = &self.routines;
        let runs = state.detail.as_ref().map(|reply| &reply.runs);
        let refresh = button("refresh-routine-run", "Refresh")
            .disabled(state.request.is_some())
            .on_click(cx.listener(|app, _, window, cx| app.refresh_routines(window, cx)));
        let Some(run) = runs.and_then(|runs| {
            runs.iter()
                .find(|run| run.id == id && run.routine == routine)
        }) else {
            return column().child(refresh);
        };
        let title = state
            .detail
            .as_ref()
            .and_then(|reply| {
                reply
                    .definitions
                    .iter()
                    .find(|definition| definition.id == routine)
            })
            .map(|definition| definition.title.clone())
            .unwrap_or_else(|| "Run details".into());
        let (tone, status) = run_status(run);
        let time = format_time(run.scheduled_at);
        let cause = run.event.as_ref().map_or_else(
            || {
                if run.recovered_from.is_some() {
                    "Backup recovery".into()
                } else if run.occurrence.starts_with("manual:") {
                    "Run now".into()
                } else {
                    "Calendar".into()
                }
            },
            |event| format!("Event · {} / {}", event.source, event.name),
        );
        let busy = state.request.is_some();
        let cancel_id = run.id.clone();
        let open_thread = run.thread.as_deref().and_then(|id| {
            let attempt = run
                .attempts
                .iter()
                .rev()
                .find(|attempt| attempt.thread.as_deref() == Some(id))
                .or_else(|| run.attempts.last())?;
            Some((
                Scope {
                    project: run.folder.clone()?,
                    route: attempt.route.route.clone(),
                },
                id.to_owned(),
            ))
        });
        let previous = run
            .previous_thread
            .clone()
            .zip(run.folder.clone())
            .and_then(|(id, project)| {
                let attempt = runs
                    .into_iter()
                    .flatten()
                    .flat_map(|run| &run.attempts)
                    .find(|attempt| attempt.thread.as_deref() == Some(&id))
                    .or_else(|| run.attempts.first())?;
                Some((
                    Scope {
                        project,
                        route: attempt.route.route.clone(),
                    },
                    id,
                ))
            });
        let mut view = column()
            .child(
                arcade::card(palette)
                    .child(
                        actions()
                            .justify_between()
                            .child(label(title).min_w_0())
                            .child(arcade::status_pill(palette, tone, status, cx)),
                    )
                    .child(note(time, palette))
                    .child(note(cause, palette))
                    .child(note(format!("Routine revision {}", run.revision), palette)),
            )
            .child(
                actions()
                    .when_some(open_thread, |row, (scope, id)| {
                        let title = if run.status == RoutineStatus::Waiting {
                            "Answer in thread"
                        } else {
                            "Open thread"
                        };
                        row.child(arcade::primary_keycap(
                            self.routine_thread_button("routine-open-thread", title, scope, id, cx),
                            palette,
                        ))
                    })
                    .when_some(previous, |row, (scope, id)| {
                        row.child(self.routine_thread_button(
                            "routine-previous-thread",
                            "Previous lead thread",
                            scope,
                            id,
                            cx,
                        ))
                    })
                    .when(!run.status.terminal(), |row| {
                        row.child(
                            button("cancel-routine-run", "Cancel run")
                                .disabled(busy)
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.request_routine(
                                        RoutineRequest::Cancel {
                                            run: cancel_id.clone(),
                                        },
                                        Outcome::Cancel,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .child(refresh),
            );
        if let Some(error) = &run.error {
            view = view.child(arcade::banner(
                palette,
                Tone::Warning,
                "RUN DETAILS",
                error.clone(),
                cx,
            ));
        }
        if run.can_recover {
            let interrupted = run.id.clone();
            view = view.child(
                arcade::card(palette)
                    .child(note(
                        "Review any tool actions that may have completed in the interrupted thread before resuming from its last checkpoint.",
                        palette,
                    ))
                    .child(
                        button("routine-resume-on-backup", "Resume on backup")
                            .disabled(busy)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                light_tap();
                                app.request_routine(
                                    RoutineRequest::Recover { run: interrupted.clone() },
                                    Outcome::Recover,
                                    window,
                                    cx,
                                );
                            })),
                    ),
            );
        }
        if let Some(source) = &run.recovered_from {
            let source = source.clone();
            let routine = routine.to_owned();
            view = view.child(
                actions().child(
                    button("routine-interrupted-source", "Open interrupted run")
                        .disabled(busy)
                        .on_click(cx.listener(move |app, _, window, cx| {
                            light_tap();
                            app.routines.page = Page::Run {
                                routine: routine.clone(),
                                run: source.clone(),
                            };
                            app.refresh_routines(window, cx);
                        })),
                ),
            );
        }
        if let Some(output) = &run.output {
            view = view
                .child(arcade::section_rule(palette, "OUTPUT", cx))
                .child(arcade::card(palette).child(output.clone()));
        }
        if !run.attempts.is_empty() {
            view = view.child(arcade::section_rule(palette, "ATTEMPTS", cx));
        }
        for (index, attempt) in run.attempts.iter().enumerate().rev() {
            let mut card = arcade::card(palette)
                .child(label(attempt.route.route.label()))
                .child(note(format_time(attempt.started_at), palette))
                .child(note(
                    attempt.actual_model.as_ref().map_or_else(
                        || {
                            format!(
                                "Model · {}",
                                attempt.route.model.as_deref().unwrap_or("Runtime default")
                            )
                        },
                        |actual| format!("Actual model · {actual}"),
                    ),
                    palette,
                ));
            if let Some(reason) = &attempt.reason {
                card = card.child(note(reason.clone(), palette));
            }
            if let Some((thread, project)) = attempt.thread.clone().zip(run.folder.clone()) {
                let scope = Scope {
                    project,
                    route: attempt.route.route.clone(),
                };
                card = card.child(self.routine_thread_button(
                    ("routine-open-attempt", index),
                    "Open attempt thread",
                    scope,
                    thread,
                    cx,
                ));
            }
            view = view.child(card);
        }
        view
    }

    fn routine_thread_button(
        &self,
        key: impl Into<gpui::ElementId>,
        title: &'static str,
        scope: Scope,
        id: String,
        cx: &mut Context<Self>,
    ) -> gpui_component::button::Button {
        button(key, title)
            .disabled(self.busy)
            .on_click(cx.listener(move |app, _, window, cx| {
                light_tap();
                app.open_catalog_row(scope.clone(), id.clone(), window, cx);
            }))
    }
}

fn latest_run<'a>(runs: &'a [RoutineRun], routine: &str) -> Option<&'a RoutineRun> {
    let runs = || runs.iter().filter(|run| run.routine == routine);
    runs()
        .find(|run| run.status == RoutineStatus::Waiting)
        .or_else(|| runs().max_by_key(|run| run.scheduled_at))
}

fn run_priority(run: &RoutineRun) -> u8 {
    match run.status {
        RoutineStatus::Waiting => 0,
        RoutineStatus::Failed | RoutineStatus::Interrupted => 1,
        RoutineStatus::Running | RoutineStatus::Starting | RoutineStatus::Queued => 2,
        _ => 3,
    }
}

fn run_status(run: &RoutineRun) -> (Tone, &'static str) {
    match run.status {
        RoutineStatus::Waiting => (Tone::Warning, "Needs you"),
        RoutineStatus::Failed => (Tone::Error, "Failed"),
        RoutineStatus::Interrupted => (Tone::Warning, "Interrupted"),
        RoutineStatus::Running => (Tone::Success, "Running"),
        RoutineStatus::Starting => (Tone::Accent, "Starting"),
        RoutineStatus::Queued => (Tone::Muted, "Queued"),
        RoutineStatus::Cancelled => (Tone::Muted, "Cancelled"),
        RoutineStatus::Completed => (Tone::Success, "Completed"),
    }
}

fn routine_status(
    definition: &RoutineDefinition,
    run: Option<&RoutineRun>,
) -> (Tone, &'static str) {
    if definition.archived {
        (Tone::Muted, "Archived")
    } else if let Some(run) = run.filter(|run| run_priority(run) < 2) {
        run_status(run)
    } else if !definition.enabled {
        (Tone::Muted, "Paused")
    } else {
        run.map(run_status).unwrap_or((Tone::Accent, "Ready"))
    }
}

fn route_caption(route: &RoutineRoute) -> String {
    let mut caption = format!("{} · {}", route.route.label(), route.access.label());
    if let Some(model) = &route.model {
        caption.push_str(&format!(" · {model}"));
    }
    caption
}

fn trigger_caption(definition: &RoutineDefinition, next: Option<i64>) -> String {
    let calendar = definition.schedule.as_ref().map(|schedule| {
        let clock =
            |name, hour, minute| format!("{name} at {hour:02}:{minute:02} {}", schedule.timezone);
        let mut timing = match schedule.time {
            RoutineTime::Interval { hours } => format!("Every {hours} h"),
            RoutineTime::Once { hour, minute, .. } => clock("Once", hour, minute),
            RoutineTime::Daily { hour, minute } => clock("Daily", hour, minute),
            RoutineTime::Weekly { hour, minute, .. } => clock("Weekly", hour, minute),
        };
        if let Some(time) = next {
            timing.push_str(&format!(" · Next {}", format_time(time)));
        }
        timing
    });
    let event = definition
        .event
        .as_ref()
        .map(|event| format!("{} / {}", event.source, event.name));
    match (calendar, event) {
        (Some(calendar), Some(event)) => format!("{calendar} · {event}"),
        (Some(trigger), None) | (None, Some(trigger)) => trigger,
        (None, None) => "Run on demand".into(),
    }
}
