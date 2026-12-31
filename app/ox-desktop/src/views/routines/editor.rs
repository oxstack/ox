//! Structured routine editor backed by the owning host.
use super::{Library, datetime, label};
use crate::{
    appearance::{Palette, Step},
    kit::{
        DropdownMenu, button, choice_button, col, field, input, menu_item, micro_label, row, small,
    },
};
use gpui::{prelude::*, *};
use gpui_component::input::{InputState, Textarea, TextareaState};
use ox_desk_core::{
    routines::{
        RoutineCheckout, RoutineDefinition, RoutineRoute, RoutineSchedule, RoutineSubscription,
        RoutineTime, WEEKDAYS, editor_timezone,
    },
    runtime::Access,
    store::Route,
};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Calendar {
    None,
    Once,
    Daily,
    Weekly,
    Interval,
}

struct Agent {
    route: Route,
    access: Access,
    model: Entity<InputState>,
}

impl Agent {
    fn new(route: &RoutineRoute, w: &mut Window, cx: &mut App) -> Self {
        Self {
            route: route.route.clone(),
            access: route.access,
            model: field(
                route.model.as_deref().unwrap_or(""),
                "Route default",
                false,
                w,
                cx,
            ),
        }
    }

    fn read(&self, cx: &App) -> RoutineRoute {
        RoutineRoute {
            route: self.route.clone(),
            access: self.access,
            model: optional_value(&self.model, cx),
        }
    }
}

pub(super) fn supports_routine(route: &Route) -> bool {
    !Access::choices(route.runtime).is_empty()
}

pub(super) fn default_access(route: &Route) -> Access {
    match route.runtime {
        ox_desk_core::runtime::Runtime::Codex
        | ox_desk_core::runtime::Runtime::OpenCode
        | ox_desk_core::runtime::Runtime::Oxa => Access::Workspace,
        _ => Access::Default,
    }
}

pub(super) struct Draft {
    pub(super) base: RoutineDefinition,
    title: Entity<InputState>,
    instructions: Entity<TextareaState>,
    calendar: Calendar,
    date: Entity<InputState>,
    time: Entity<InputState>,
    timezone: Entity<InputState>,
    hours: Entity<InputState>,
    weekdays: Vec<u8>,
    skip_missed: bool,
    use_event: bool,
    event_source: Entity<InputState>,
    event_name: Entity<InputState>,
    event_matches: Entity<InputState>,
    project: Option<String>,
    folder: Entity<InputState>,
    checkout: RoutineCheckout,
    gate_command: Entity<InputState>,
    gate_timeout_seconds: Entity<InputState>,
    primary: Agent,
    backup: Option<Agent>,
    continuing: bool,
    pub(super) preview: Option<(RoutineSchedule, Vec<i64>)>,
}

impl Draft {
    pub(super) fn new(base: RoutineDefinition, w: &mut Window, cx: &mut App) -> Self {
        let time = base.schedule.as_ref().map(|s| &s.time);
        let (calendar, date, hour, minute, weekdays) = match time {
            Some(RoutineTime::Once { date, hour, minute }) => {
                (Calendar::Once, date.as_str(), *hour, *minute, Vec::new())
            }
            Some(RoutineTime::Daily { hour, minute }) => {
                (Calendar::Daily, "", *hour, *minute, Vec::new())
            }
            Some(RoutineTime::Weekly {
                weekdays,
                hour,
                minute,
            }) => (Calendar::Weekly, "", *hour, *minute, weekdays.clone()),
            Some(RoutineTime::Interval { .. }) => (Calendar::Interval, "", 9, 0, Vec::new()),
            None => (Calendar::None, "", 9, 0, Vec::new()),
        };
        let event = base.event.as_ref();
        let instructions = cx.new(|cx| {
            TextareaState::new(w, cx)
                .auto_grow(4, 10)
                .placeholder(
                    "Summarize the changes in this project and list any decisions I need to make.",
                )
                .default_value(base.instructions.clone())
        });
        Self {
            title: field(&base.title, "Weekly project digest", false, w, cx),
            instructions,
            calendar,
            date: field(date, "YYYY-MM-DD", false, w, cx),
            time: field(&format!("{hour:02}:{minute:02}"), "09:00", false, w, cx),
            hours: field(
                &match time {
                    Some(RoutineTime::Interval { hours }) => hours.to_string(),
                    _ => "1".into(),
                },
                "1",
                false,
                w,
                cx,
            ),
            timezone: field(
                &editor_timezone(base.schedule.as_ref(), iana_time_zone::get_timezone().ok()),
                "Europe/Oslo",
                false,
                w,
                cx,
            ),
            weekdays,
            skip_missed: base.schedule.as_ref().is_some_and(|s| s.skip_missed),
            use_event: event.is_some(),
            event_source: field(
                event.map_or("", |e| e.source.as_str()),
                "monitoring",
                false,
                w,
                cx,
            ),
            event_name: field(
                event.map_or("", |e| e.name.as_str()),
                "memory.high",
                false,
                w,
                cx,
            ),
            event_matches: field(
                &event
                    .filter(|e| !e.matches.is_empty())
                    .and_then(|e| serde_json::to_string(&e.matches).ok())
                    .unwrap_or_default(),
                r#"{"severity":"high"}"#,
                false,
                w,
                cx,
            ),
            project: base.project.clone(),
            folder: field(
                &base
                    .folder
                    .as_ref()
                    .map_or_else(String::new, |p| p.display().to_string()),
                "Host scratch folder",
                false,
                w,
                cx,
            ),
            checkout: base.checkout,
            gate_command: field(
                base.gate_command.as_deref().unwrap_or(""),
                "test -n \"$(git status --porcelain)\"",
                false,
                w,
                cx,
            ),
            gate_timeout_seconds: field(
                &base
                    .gate_timeout_seconds
                    .map_or_else(String::new, |secs| secs.to_string()),
                "60 (0 = no limit)",
                false,
                w,
                cx,
            ),
            primary: Agent::new(&base.primary, w, cx),
            backup: base.backup.as_ref().map(|r| Agent::new(r, w, cx)),
            continuing: base.continuing,
            preview: None,
            base,
        }
    }

    pub(super) fn focus(&self, w: &mut Window, cx: &mut App) {
        self.instructions.read(cx).focus_handle(cx).focus(w, cx);
    }

    pub(super) fn schedule(&self, cx: &App) -> Result<Option<RoutineSchedule>, String> {
        if self.calendar == Calendar::None {
            return Ok(None);
        }
        if self.calendar == Calendar::Interval {
            let hours = self
                .hours
                .read(cx)
                .value()
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|hours| *hours > 0)
                .ok_or("Enter a positive number of hours.")?;
            return Ok(Some(RoutineSchedule {
                timezone: "UTC".into(),
                skip_missed: self.skip_missed,
                time: RoutineTime::Interval { hours },
            }));
        }
        use chrono::Timelike;
        let value = self.time.read(cx).value();
        let local = chrono::NaiveTime::parse_from_str(value.trim(), "%H:%M")
            .map_err(|_| "Enter a 24-hour time such as 09:00.".to_owned())?;
        let hour = local.hour() as u8;
        let minute = local.minute() as u8;
        let time = match self.calendar {
            Calendar::None | Calendar::Interval => return Ok(None),
            Calendar::Once => {
                let date = required_value(&self.date, "Enter a date in YYYY-MM-DD form.", cx)?;
                chrono::NaiveDate::parse_from_str(&date, "%Y-%m-%d")
                    .map_err(|_| "Enter a date in YYYY-MM-DD form.".to_owned())?;
                RoutineTime::Once { date, hour, minute }
            }
            Calendar::Daily => RoutineTime::Daily { hour, minute },
            Calendar::Weekly if self.weekdays.is_empty() => {
                return Err("Choose at least one weekday.".into());
            }
            Calendar::Weekly => RoutineTime::Weekly {
                weekdays: self.weekdays.clone(),
                hour,
                minute,
            },
        };
        Ok(Some(RoutineSchedule {
            timezone: required_value(
                &self.timezone,
                "Enter an IANA timezone, such as Europe/Oslo or UTC.",
                cx,
            )?,
            skip_missed: self.skip_missed,
            time,
        }))
    }

    pub(super) fn read(&self, cx: &App) -> Result<RoutineDefinition, String> {
        let mut definition = self.base.clone();
        definition.title = required_value(&self.title, "Give the routine a title.", cx)?;
        definition.instructions = self.instructions.read(cx).value().to_string();
        if definition.instructions.trim().is_empty() {
            return Err("Describe what the agent should do.".into());
        }
        definition.schedule = self.schedule(cx)?;
        definition.event = if self.use_event {
            let matches = optional_value(&self.event_matches, cx)
                .map(|text| {
                    serde_json::from_str(&text)
                        .map_err(|_| "Event field matches must be a JSON object.".to_owned())
                })
                .transpose()?
                .unwrap_or_default();
            Some(RoutineSubscription {
                source: required_value(&self.event_source, "Enter an event source.", cx)?,
                name: required_value(&self.event_name, "Enter an event name.", cx)?,
                matches,
            })
        } else {
            None
        };
        definition.project.clone_from(&self.project);
        definition.folder = optional_value(&self.folder, cx).map(PathBuf::from);
        if definition.folder.is_none() && self.checkout == RoutineCheckout::Worktree {
            return Err(
                "Choose a Git repository working folder for isolated worktrees, or switch Checkout isolation to Working folder."
                    .into(),
            );
        }
        definition.checkout = self.checkout;
        definition.gate_command = optional_value(&self.gate_command, cx);
        definition.gate_timeout_seconds = if definition.gate_command.is_some() {
            parse_gate_timeout_seconds(optional_value(&self.gate_timeout_seconds, cx).as_deref())?
        } else {
            None
        };
        definition.primary = self.primary.read(cx);
        definition.backup = self.backup.as_ref().map(|agent| agent.read(cx));
        definition.continuing = self.continuing && self.checkout != RoutineCheckout::Worktree;
        Ok(definition)
    }
}

impl Draft {
    fn rebase(
        &self,
        current: &RoutineDefinition,
        w: &mut Window,
        cx: &mut Context<Library>,
    ) -> Result<Self, String> {
        let edits = self.read(cx)?;
        let mut merged = current.clone();
        macro_rules! keep_edits {
            ($($field:ident),+ $(,)?) => {
                $(if edits.$field != self.base.$field {
                    merged.$field = edits.$field;
                })+
            };
        }
        keep_edits!(
            title,
            instructions,
            project,
            folder,
            checkout,
            gate_command,
            gate_timeout_seconds,
            schedule,
            event,
            primary,
            backup,
            continuing
        );
        let mut result = Self::new(merged, w, cx);
        result.base = current.clone();
        Ok(result)
    }
}

fn optional_value(editor: &Entity<InputState>, cx: &App) -> Option<String> {
    let value = editor.read(cx).value();
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn required_value(editor: &Entity<InputState>, message: &str, cx: &App) -> Result<String, String> {
    optional_value(editor, cx).ok_or_else(|| message.to_owned())
}

fn parse_gate_timeout_seconds(raw: Option<&str>) -> Result<Option<u64>, String> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    raw.parse::<u64>().map(Some).map_err(|_| {
        "Enter a non-negative whole number of seconds for the gate timeout (0 disables the timeout)."
            .to_owned()
    })
}

fn option_menu<T: Clone + PartialEq + 'static>(
    p: Palette,
    id: &'static str,
    label: String,
    selected: T,
    options: Vec<(T, String)>,
    handler: impl Fn(T, &mut Draft, &mut Window, &mut Context<Library>) + Clone + 'static,
    cx: &Context<Library>,
) -> impl IntoElement {
    let owner = cx.weak_entity();
    button(p, id, format!("{label}  ▾"), false, true, |_, _, _| {}).dropdown_menu(
        move |mut menu, _, _| {
            for (value, title) in &options {
                let chosen = value == &selected;
                let (owner, value, handler) = (owner.clone(), value.clone(), handler.clone());
                menu = menu.item(menu_item(title.clone()).checked(chosen).on_click(
                    move |_, w, cx| {
                        let _ = owner.update(cx, |s, cx| {
                            if let Some(draft) = &mut s.draft
                                && !s.busy
                            {
                                handler(value.clone(), draft, w, cx);
                                cx.notify();
                            }
                        });
                    },
                ));
            }
            menu
        },
    )
}

impl Library {
    pub(super) fn editor(
        &self,
        draft: &Draft,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let title = if draft.base.id.is_empty() {
            "New routine"
        } else {
            "Edit routine"
        };
        let mut body = crate::preferences::layout::measure().gap_4();
        body = body.child(
            col()
                .gap_2()
                .child(
                    div()
                        .text_size(p.text(Step::Title))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("What should the agent do?"),
                )
                .child(Textarea::new(&draft.instructions).accessibility_id("routine.instructions"))
                .child(label(
                    p,
                    "Title",
                    crate::platform::layout_probe::mark_element(
                        input(&draft.title).relative(),
                        &"routine-title-field".into(),
                        &"Routine title".into(),
                        !self.busy,
                    ),
                )),
        );
        if let Some(latest) = &self.conflict {
            let current = latest.clone();
            let rebase = latest.clone();
            body = body.child(
                col()
                    .gap_2()
                    .child(small(
                        p,
                        format!(
                            "Revision {} was saved by {}.",
                            latest.revision, latest.updated_by
                        ),
                    ))
                    .child(small(p, format!("Current title · {}", latest.title)))
                    .child(small(
                        p,
                        format!("Current instruction · {}", latest.instructions),
                    ))
                    .child(small(p, format!("Current trigger · {}", latest.trigger())))
                    .child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .child(button(
                                p,
                                "routine-rebase-revision",
                                "Keep my changes",
                                false,
                                !self.busy,
                                cx.listener(move |s, _, w, cx| {
                                    let Some(draft) = &s.draft else { return };
                                    match draft.rebase(&rebase, w, cx) {
                                        Ok(draft) => {
                                            s.draft = Some(draft);
                                            s.conflict = None;
                                            s.error = None;
                                        }
                                        Err(error) => s.error = Some(error),
                                    }
                                    cx.notify();
                                }),
                            ))
                            .child(button(
                                p,
                                "routine-reload-revision",
                                "Load current revision",
                                false,
                                !self.busy,
                                cx.listener(move |s, _, w, cx| s.edit(current.clone(), w, cx)),
                            )),
                    ),
            );
        }
        body = body.child(self.triggers(draft, p, cx));

        let selected_project = self
            .target
            .projects
            .iter()
            .find(|project| Some(&project.id) == draft.project.as_ref());
        let projects = std::iter::once((None, "Host-wide".into()))
            .chain(
                self.target
                    .projects
                    .iter()
                    .map(|project| (Some(project.id.clone()), project.name.clone())),
            )
            .collect();
        let project_picker = option_menu(
            p,
            "routine-project",
            selected_project.map_or_else(
                || {
                    if draft.project.is_some() {
                        "Missing project".into()
                    } else {
                        "Host-wide".into()
                    }
                },
                |p| p.name.clone(),
            ),
            draft.project.clone(),
            projects,
            |value, draft, w, cx| {
                draft.project = value;
                if draft.project.is_none() {
                    draft.checkout = RoutineCheckout::Folder;
                }
                draft
                    .folder
                    .update(cx, |field, cx| field.set_value("", w, cx));
            },
            cx,
        );
        let mut workspace = col()
            .gap_2()
            .child(micro_label(p, "WORKSPACE"))
            .child(row().child(project_picker))
            .child(label(p, "Working folder", input(&draft.folder)));
        if let Some(project) = selected_project {
            let mut folders = row().flex_wrap().gap_2();
            for (index, folder) in project.folders.iter().enumerate() {
                let folder = folder.display().to_string();
                let selected = optional_value(&draft.folder, cx).as_ref() == Some(&folder);
                let tooltip = folder.clone();
                folders = folders.child(
                    choice_button(
                        p,
                        ("routine-folder", index),
                        PathBuf::from(&folder)
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or(&folder)
                            .to_owned(),
                        selected,
                        !self.busy,
                        cx.listener(move |s, _, w, cx| {
                            if let Some(draft) = &s.draft {
                                draft
                                    .folder
                                    .update(cx, |field, cx| field.set_value(folder.clone(), w, cx));
                                cx.notify();
                            }
                        }),
                    )
                    .tooltip(tooltip),
                );
            }
            workspace = workspace.child(folders);
        }
        let has_working_folder = optional_value(&draft.folder, cx).is_some();
        let checkout_choices = row()
            .gap_2()
            .flex_wrap()
            .child(choice_button(
                p,
                "routine-checkout-folder",
                "Working folder",
                draft.checkout == RoutineCheckout::Folder,
                !self.busy,
                cx.listener(|s, _, _, cx| {
                    if let Some(draft) = &mut s.draft {
                        draft.checkout = RoutineCheckout::Folder;
                        cx.notify();
                    }
                }),
            ))
            .child(choice_button(
                p,
                "routine-checkout-worktree",
                "Isolated worktree per run",
                draft.checkout == RoutineCheckout::Worktree,
                !self.busy && has_working_folder,
                cx.listener(|s, _, _, cx| {
                    if let Some(draft) = &mut s.draft {
                        draft.checkout = RoutineCheckout::Worktree;
                        draft.continuing = false;
                        cx.notify();
                    }
                }),
            ));
        let checkout_caption = if !has_working_folder && draft.checkout == RoutineCheckout::Worktree
        {
            "Isolated worktrees require a Git repository working folder — the host scratch folder is not a Git repository."
        } else if !has_working_folder {
            "Uses the non-Git host scratch folder. Enter a Git repository working folder above to enable isolated per-run worktrees."
        } else if draft.checkout == RoutineCheckout::Worktree {
            "Each run starts in a fresh Git worktree under .worktrees/ on its own ox/* branch."
        } else {
            "Runs directly in the configured working folder."
        };
        let supports_gates = self.target.routine_gates
            || draft.base.gate_command.is_some()
            || draft.base.checkout == RoutineCheckout::Worktree;
        let has_gate_command = optional_value(&draft.gate_command, cx).is_some();
        workspace = workspace
            .child(label(p, "Checkout isolation", checkout_choices))
            .child(small(p, checkout_caption))
            .when(supports_gates, |workspace| {
                workspace
                    .child(label(
                        p,
                        "Gate command (optional)",
                        crate::platform::layout_probe::mark_element(
                            input(&draft.gate_command).relative(),
                            &"routine-gate-command".into(),
                            &"Routine gate command".into(),
                            !self.busy,
                        ),
                    ))
                    .when(has_gate_command, |workspace| {
                        workspace.child(
                            label(
                                p,
                                "Gate timeout (seconds)",
                                crate::platform::layout_probe::mark_element(
                                    input(&draft.gate_timeout_seconds).relative(),
                                    &"routine-gate-timeout".into(),
                                    &"Routine gate timeout in seconds".into(),
                                    !self.busy,
                                ),
                            )
                            .w(px(220.)),
                        )
                    })
                    .child(small(
                        p,
                        "Runs in the target checkout before starting the turn (60s default timeout; set 0 for no limit). Exit 0 proceeds; non-zero records Skipped by gate without spending model tokens.",
                    ))
            });
        body = body.child(workspace).child(self.agent(draft, false, p, cx));
        if draft.backup.is_some() {
            body = body.child(self.agent(draft, true, p, cx));
        }
        body = body.child(row().child(button(
            p,
            "routine-toggle-backup",
            if draft.backup.is_some() {
                "Remove backup"
            } else {
                "Add backup"
            },
            false,
            !self.busy,
            cx.listener(|s, _, w, cx| {
                if let Some(draft) = &mut s.draft {
                    draft.backup = draft
                        .backup
                        .is_none()
                        .then(|| Agent::new(&draft.primary.read(cx), w, cx));
                    cx.notify();
                }
            }),
        )));
        let mut threads = row().gap_2().flex_wrap();
        let worktree_mode = draft.checkout == RoutineCheckout::Worktree;
        for (value, title) in [(false, "Fresh thread"), (true, "Continuing thread")] {
            threads = threads.child(choice_button(
                p,
                ("routine-thread-kind", usize::from(value)),
                title,
                value == (draft.continuing && !worktree_mode),
                !self.busy && !(value && worktree_mode),
                cx.listener(move |s, _, _, cx| {
                    if let Some(draft) = &mut s.draft {
                        draft.continuing = value;
                        cx.notify();
                    }
                }),
            ));
        }
        body = body.child(label(p, "Thread", threads));

        col()
            .flex_1()
            .min_h_0()
            .child(
                row()
                    .flex_wrap()
                    .gap_2()
                    .justify_between()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(p.line))
                    .child(div().text_size(p.text(Step::Title)).child(title))
                    .child(small(p, format!("Host · {}", self.target.name))),
            )
            .child(
                col()
                    .id("routine-editor")
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_y_scroll()
                    .p_4()
                    .child(body),
            )
            .child(
                row()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .border_t_1()
                    .border_color(rgb(p.line))
                    .child(button(
                        p,
                        "save-routine",
                        if self.busy {
                            "Working…"
                        } else {
                            "Save routine"
                        },
                        true,
                        !self.busy,
                        cx.listener(|s, _, w, cx| s.save(w, cx)),
                    ))
                    .child(button(
                        p,
                        "cancel-routine-editor",
                        "Back",
                        false,
                        !self.busy,
                        cx.listener(|s, _, _, cx| {
                            s.draft = None;
                            s.conflict = None;
                            s.error = None;
                            cx.notify();
                        }),
                    )),
            )
    }

    fn triggers(&self, draft: &Draft, p: Palette, cx: &mut Context<Self>) -> Div {
        let mut choices = row().gap_2().flex_wrap();
        for (index, (kind, title)) in [
            (Calendar::None, "No schedule"),
            (Calendar::Once, "Once"),
            (Calendar::Daily, "Daily"),
            (Calendar::Weekly, "Weekly"),
            (Calendar::Interval, "Every X hours"),
        ]
        .into_iter()
        .enumerate()
        {
            choices = choices.child(choice_button(
                p,
                ("routine-calendar", index),
                title,
                draft.calendar == kind,
                !self.busy,
                cx.listener(move |s, _, _, cx| {
                    if let Some(draft) = &mut s.draft {
                        draft.calendar = kind;
                        draft.preview = None;
                        cx.notify();
                    }
                }),
            ));
        }
        let mut form = col()
            .gap_2()
            .child(micro_label(p, "TRIGGERS"))
            .child(choices);
        if draft.calendar != Calendar::None {
            let mut schedule = row().gap_2().flex_wrap();
            if draft.calendar == Calendar::Once {
                schedule = schedule.child(label(p, "Date", input(&draft.date)).w(px(144.)));
            }
            schedule = if draft.calendar == Calendar::Interval {
                schedule.child(label(p, "Hours between runs", input(&draft.hours)).w(px(168.)))
            } else {
                schedule
                    .child(label(p, "Time", input(&draft.time)).w(px(100.)))
                    .child(label(p, "Timezone", input(&draft.timezone)).w(px(216.)))
            };
            form = form.child(schedule);
            if draft.calendar == Calendar::Weekly {
                let mut days = row().gap_1().flex_wrap();
                for (index, day) in WEEKDAYS.into_iter().enumerate() {
                    let number = index as u8 + 1;
                    days = days.child(choice_button(
                        p,
                        ("routine-weekday", index),
                        day,
                        draft.weekdays.contains(&number),
                        !self.busy,
                        cx.listener(move |s, _, _, cx| {
                            if let Some(draft) = &mut s.draft {
                                if draft.weekdays.contains(&number) {
                                    draft.weekdays.retain(|d| *d != number);
                                } else {
                                    draft.weekdays.push(number);
                                    draft.weekdays.sort_unstable();
                                }
                                draft.preview = None;
                                cx.notify();
                            }
                        }),
                    ));
                }
                form = form.child(label(p, "Days", days));
            }
            let mut missed = row().gap_2().flex_wrap();
            for (skip, title) in [(false, "Catch up once"), (true, "Skip missed runs")] {
                missed = missed.child(choice_button(
                    p,
                    ("routine-missed", usize::from(skip)),
                    title,
                    draft.skip_missed == skip,
                    !self.busy,
                    cx.listener(move |s, _, _, cx| {
                        if let Some(draft) = &mut s.draft {
                            draft.skip_missed = skip;
                            draft.preview = None;
                            cx.notify();
                        }
                    }),
                ));
            }
            form = form
                .child(label(p, "When the host sleeps", missed))
                .child(row().child(button(
                    p,
                    "routine-preview",
                    "Preview schedule",
                    false,
                    !self.busy,
                    cx.listener(|s, _, w, cx| s.preview(w, cx)),
                )));
            if let Some((schedule, times)) = &draft.preview
                && draft.schedule(cx).ok().flatten().as_ref() == Some(schedule)
            {
                if times.is_empty() {
                    form = form.child(small(p, "No upcoming occurrences."));
                } else {
                    let mut preview = col()
                        .gap_1()
                        .child(micro_label(p, "UPCOMING · YOUR TIMEZONE"));
                    for time in times {
                        preview = preview.child(small(p, datetime(*time)));
                    }
                    form = form.child(preview);
                }
            }
        }
        form = form.child(row().child(choice_button(
            p,
            "routine-event",
            if draft.use_event {
                "Named event"
            } else {
                "Add event trigger"
            },
            draft.use_event,
            !self.busy,
            cx.listener(|s, _, _, cx| {
                if let Some(draft) = &mut s.draft {
                    draft.use_event = !draft.use_event;
                    cx.notify();
                }
            }),
        )));
        if draft.use_event {
            form = form
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .child(label(p, "Event source", input(&draft.event_source)).w(px(216.)))
                        .child(label(p, "Event name", input(&draft.event_name)).w(px(216.))),
                )
                .child(label(
                    p,
                    "Optional field matches · JSON object",
                    input(&draft.event_matches),
                ));
        }
        form
    }

    fn agent(&self, draft: &Draft, backup: bool, p: Palette, cx: &mut Context<Self>) -> Div {
        let agent = if backup {
            draft.backup.as_ref().unwrap_or(&draft.primary)
        } else {
            &draft.primary
        };
        let routes = self
            .target
            .routes
            .iter()
            .chain((!self.target.routes.contains(&agent.route)).then_some(&agent.route))
            .filter(|route| supports_routine(route))
            .map(|route| (route.clone(), route.label()))
            .collect();
        let access = Access::choices(agent.route.runtime);
        let access_options = if access.is_empty() {
            vec![(agent.access, agent.access.label().to_owned())]
        } else {
            access
                .iter()
                .map(|access| (*access, access.label().to_owned()))
                .collect()
        };
        let route_pick = option_menu(
            p,
            if backup {
                "routine-backup-route"
            } else {
                "routine-primary-route"
            },
            agent.route.label(),
            agent.route.clone(),
            routes,
            move |route, draft, w, cx| {
                if let Some(agent) = draft.agent_mut(backup)
                    && agent.route != route
                {
                    agent.access = default_access(&route);
                    agent.route = route;
                    agent
                        .model
                        .update(cx, |field, cx| field.set_value("", w, cx));
                }
            },
            cx,
        );
        let access_pick = option_menu(
            p,
            if backup {
                "routine-backup-access"
            } else {
                "routine-primary-access"
            },
            agent.access.label().to_owned(),
            agent.access,
            access_options,
            move |access, draft, _, _| {
                if let Some(agent) = draft.agent_mut(backup) {
                    agent.access = access;
                }
            },
            cx,
        );
        col()
            .gap_2()
            .child(micro_label(
                p,
                if backup { "BACKUP AGENT" } else { "AGENT" },
            ))
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(route_pick)
                    .child(access_pick),
            )
            .child(label(p, "Model override", input(&agent.model)))
    }
}

impl Draft {
    fn agent_mut(&mut self, backup: bool) -> Option<&mut Agent> {
        if backup {
            self.backup.as_mut()
        } else {
            Some(&mut self.primary)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{default_access, parse_gate_timeout_seconds};
    use ox_desk_core::runtime::{Access, Runtime};

    #[test]
    fn opencode_routines_default_to_workspace_access() {
        assert_eq!(
            default_access(&Runtime::OpenCode.route(Some("openrouter/fast".into()))),
            Access::Workspace
        );
        assert_eq!(
            default_access(&Runtime::Codex.route(None)),
            Access::Workspace
        );
        assert_eq!(
            default_access(&Runtime::Claude.route(None)),
            Access::Default
        );
    }

    #[test]
    fn parse_gate_timeout_seconds_accepts_blank_zero_and_positive_integers() {
        assert_eq!(parse_gate_timeout_seconds(None), Ok(None));
        assert_eq!(parse_gate_timeout_seconds(Some("   ")), Ok(None));
        assert_eq!(parse_gate_timeout_seconds(Some("0")), Ok(Some(0)));
        assert_eq!(parse_gate_timeout_seconds(Some(" 180 ")), Ok(Some(180)));
        assert!(parse_gate_timeout_seconds(Some("-1")).is_err());
        assert!(parse_gate_timeout_seconds(Some("60s")).is_err());
    }
}
