use super::*;
use crate::{keyboard_on_tap, new_thread_route::Start};
use ox_desk_core::runtime::{Access, Route, Runtime};
use std::{collections::BTreeMap, path::PathBuf, rc::Rc};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Frequency {
    Manual,
    Once,
    Daily,
    Weekly,
    Interval,
}

impl Frequency {
    const OPTIONS: [(Self, &'static str); 5] = [
        (Self::Manual, "Off"),
        (Self::Once, "Once"),
        (Self::Daily, "Daily"),
        (Self::Weekly, "Weekly"),
        (Self::Interval, "Every X hours"),
    ];
}

pub(super) struct Draft {
    base: RoutineDefinition,
    title: Field,
    instructions: Entity<TextareaState>,
    _keyboard: Subscription,
    project: Option<String>,
    folder: Field,
    checkout: RoutineCheckout,
    gate_command: Field,
    gate_timeout_seconds: Field,
    frequency: Frequency,
    date: Field,
    clock: Field,
    timezone: Field,
    hours: Field,
    weekdays: [bool; 7],
    skip_missed: bool,
    event: bool,
    source: Field,
    name: Field,
    matches: Field,
    primary: RoutineRoute,
    model: Field,
    backup: Option<RoutineRoute>,
    backup_model: Field,
    continuing: bool,
    choosing_backup: Option<bool>,
    /// The form's values when it opened. See [`Draft::contents`].
    opened_as: Vec<String>,
    /// The form was left unsaved and is open again.
    restored: bool,
}

fn supports_access(route: &Route) -> bool {
    !Access::choices(route.runtime).is_empty()
}

fn default_route(route: Route) -> RoutineRoute {
    let access = match route.runtime {
        Runtime::Codex | Runtime::OpenCode | Runtime::Oxa => Access::Workspace,
        _ => match Access::choices(route.runtime)
            .first()
            .copied()
            .unwrap_or(Access::Configured)
        {
            Access::ReadOnly => Access::Workspace,
            other => other,
        },
    };
    RoutineRoute {
        route,
        access,
        model: None,
    }
}

fn optional(text: String) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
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

impl Draft {
    fn new(base: RoutineDefinition, window: &mut Window, cx: &mut Context<Mobile>) -> Self {
        let mut weekdays = [false; 7];
        let mut date = "";
        let mut clock = (9, 0);
        let timezone = editor_timezone(base.schedule.as_ref(), iana_time_zone::get_timezone().ok());
        let mut skip_missed = false;
        let frequency = match &base.schedule {
            None => Frequency::Manual,
            Some(schedule) => {
                skip_missed = schedule.skip_missed;
                match &schedule.time {
                    RoutineTime::Interval { .. } => Frequency::Interval,
                    RoutineTime::Once {
                        date: value,
                        hour,
                        minute,
                    } => {
                        date = value;
                        clock = (*hour, *minute);
                        Frequency::Once
                    }
                    RoutineTime::Daily { hour, minute } => {
                        clock = (*hour, *minute);
                        Frequency::Daily
                    }
                    RoutineTime::Weekly {
                        weekdays: days,
                        hour,
                        minute,
                    } => {
                        for (index, selected) in weekdays.iter_mut().enumerate() {
                            *selected = days.contains(&((index + 1) as u8));
                        }
                        clock = (*hour, *minute);
                        Frequency::Weekly
                    }
                }
            }
        };
        let instructions = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 8)
                .placeholder("Summarize unresolved decisions in this folder")
                .default_value(base.instructions.clone())
        });
        let keyboard = cx.subscribe_in(&instructions, window, |_, _, event, window, cx| {
            super::super::keyboard(event, window, cx);
            cx.notify();
        });
        let title = Field::new("Routine name", &base.title, window, cx);
        let folder = Field::new(
            "Working folder on the host",
            &base
                .folder
                .as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            window,
            cx,
        );
        let date = Field::new("YYYY-MM-DD", date, window, cx);
        let clock = Field::new(
            "HH:MM",
            &format!("{:02}:{:02}", clock.0, clock.1),
            window,
            cx,
        );
        let timezone = Field::new("Europe/Oslo", &timezone, window, cx);
        let hours = Field::new(
            "1",
            &match base.schedule.as_ref().map(|s| &s.time) {
                Some(RoutineTime::Interval { hours }) => hours.to_string(),
                _ => "1".into(),
            },
            window,
            cx,
        );
        let source = Field::new(
            "monitor",
            base.event
                .as_ref()
                .map_or("", |event| event.source.as_str()),
            window,
            cx,
        );
        let name = Field::new(
            "memory.high",
            base.event.as_ref().map_or("", |event| event.name.as_str()),
            window,
            cx,
        );
        let filters = base
            .event
            .as_ref()
            .filter(|event| !event.matches.is_empty())
            .and_then(|event| serde_json::to_string(&event.matches).ok())
            .unwrap_or_default();
        let matches = Field::new("{\"severity\":\"high\"}", &filters, window, cx);
        let model = Field::new(
            "Runtime default",
            base.primary.model.as_deref().unwrap_or_default(),
            window,
            cx,
        );
        let backup_model = Field::new(
            "Runtime default",
            base.backup
                .as_ref()
                .and_then(|route| route.model.as_deref())
                .unwrap_or_default(),
            window,
            cx,
        );
        let gate_command = Field::new(
            "test -n \"$(git status --porcelain)\"",
            base.gate_command.as_deref().unwrap_or_default(),
            window,
            cx,
        );
        let gate_timeout_seconds = Field::new(
            "60 (0 = no limit)",
            &base
                .gate_timeout_seconds
                .map_or_else(String::new, |secs| secs.to_string()),
            window,
            cx,
        );
        let checkout = base.checkout;
        let mut draft = Self {
            title,
            instructions,
            _keyboard: keyboard,
            project: base.project.clone(),
            folder,
            checkout,
            gate_command,
            gate_timeout_seconds,
            frequency,
            date,
            clock,
            timezone,
            hours,
            weekdays,
            skip_missed,
            event: base.event.is_some(),
            source,
            name,
            matches,
            primary: base.primary.clone(),
            model,
            backup: base.backup.clone(),
            backup_model,
            continuing: base.continuing,
            choosing_backup: None,
            opened_as: Vec::new(),
            restored: false,
            base,
        };
        draft.opened_as = draft.contents(cx);
        draft
    }

    /// Every value the form holds, to tell an edit from an untouched form.
    fn contents(&self, cx: &App) -> Vec<String> {
        let mut contents: Vec<_> = [
            &self.title,
            &self.folder,
            &self.gate_command,
            &self.gate_timeout_seconds,
            &self.date,
            &self.clock,
            &self.timezone,
            &self.hours,
            &self.source,
            &self.name,
            &self.matches,
            &self.model,
            &self.backup_model,
        ]
        .map(|field| field.text(cx))
        .into();
        contents.push(self.instructions.read(cx).value().to_string());
        contents.push(format!(
            "{:?} {:?} {} {:?} {} {} {:?} {:?} {}",
            self.project,
            self.checkout,
            self.frequency as u8,
            self.weekdays,
            self.skip_missed,
            self.event,
            self.primary,
            self.backup,
            self.continuing,
        ));
        contents
    }

    fn schedule(&self, cx: &App) -> Result<Option<RoutineSchedule>, String> {
        if self.frequency == Frequency::Manual {
            return Ok(None);
        }
        if self.frequency == Frequency::Interval {
            let hours = self
                .hours
                .text(cx)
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
        let clock = self.clock.text(cx);
        let (hour, minute) = clock
            .trim()
            .split_once(':')
            .and_then(|(hour, minute)| Some((hour.parse::<u8>().ok()?, minute.parse::<u8>().ok()?)))
            .filter(|(hour, minute)| *hour < 24 && *minute < 60)
            .ok_or("Enter the time in 24-hour format, such as 09:30.")?;
        let time = match self.frequency {
            Frequency::Manual | Frequency::Interval => return Ok(None),
            Frequency::Once => RoutineTime::Once {
                date: optional(self.date.text(cx)).ok_or("Enter a date as YYYY-MM-DD.")?,
                hour,
                minute,
            },
            Frequency::Daily => RoutineTime::Daily { hour, minute },
            Frequency::Weekly => {
                let weekdays: Vec<u8> = self
                    .weekdays
                    .iter()
                    .enumerate()
                    .filter_map(|(index, selected)| selected.then_some((index + 1) as u8))
                    .collect();
                if weekdays.is_empty() {
                    return Err("Choose at least one weekday.".into());
                }
                RoutineTime::Weekly {
                    weekdays,
                    hour,
                    minute,
                }
            }
        };
        Ok(Some(RoutineSchedule {
            timezone: optional(self.timezone.text(cx)).ok_or("Enter an IANA time zone.")?,
            skip_missed: self.skip_missed,
            time,
        }))
    }

    fn definition(&self, cx: &App) -> Result<RoutineDefinition, String> {
        let title = optional(self.title.text(cx)).ok_or("Give the routine a name.")?;
        let instructions = optional(self.instructions.read(cx).value().to_string())
            .ok_or("Enter an instruction for the agent.")?;
        let event = if self.event {
            let source = optional(self.source.text(cx)).ok_or("Enter an event source.")?;
            let name = optional(self.name.text(cx)).ok_or("Enter an event name.")?;
            let matches = optional(self.matches.text(cx))
                .map(|raw| serde_json::from_str::<BTreeMap<String, serde_json::Value>>(&raw))
                .transpose()
                .map_err(|error| format!("Event field matches need a JSON object. {error}"))?
                .unwrap_or_default();
            Some(RoutineSubscription {
                source,
                name,
                matches,
            })
        } else {
            None
        };
        let mut primary = self.primary.clone();
        primary.model = optional(self.model.text(cx));
        let backup = self.backup.clone().map(|mut route| {
            route.model = optional(self.backup_model.text(cx));
            route
        });
        let folder = optional(self.folder.text(cx)).map(PathBuf::from);
        if folder.is_none() && self.checkout == RoutineCheckout::Worktree {
            return Err(
                "Choose a Git repository working folder for isolated worktrees, or switch Checkout isolation to Working folder."
                    .into(),
            );
        }
        let gate_command = optional(self.gate_command.text(cx));
        let gate_timeout_seconds = if gate_command.is_some() {
            parse_gate_timeout_seconds(optional(self.gate_timeout_seconds.text(cx)).as_deref())?
        } else {
            None
        };
        Ok(RoutineDefinition {
            title,
            instructions,
            project: self.project.clone(),
            folder,
            checkout: self.checkout,
            gate_command,
            gate_timeout_seconds,
            schedule: self.schedule(cx)?,
            event,
            primary,
            backup,
            continuing: self.continuing && self.checkout != RoutineCheckout::Worktree,
            ..self.base.clone()
        })
    }
}

fn choice(
    id: impl Into<gpui::ElementId>,
    text: impl Into<gpui::SharedString>,
    selected: bool,
) -> gpui_component::button::Button {
    button(id, text).selected(selected).toggled(selected)
}

impl Mobile {
    pub(super) fn edit_routine(
        &mut self,
        definition: Option<RoutineDefinition>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        light_tap();
        let routine = definition
            .as_ref()
            .and_then(|definition| optional(definition.id.clone()));
        if let Some(draft) = self.take_kept_draft(routine.as_deref()) {
            self.routines.page = Page::Edit { routine };
            self.show_routine_draft(draft, cx);
            return;
        }
        self.start_routine_draft(definition, window, cx);
    }

    /// Fill the form from the host's version, or from the defaults of a new
    /// routine, whatever was typed before.
    fn start_routine_draft(
        &mut self,
        definition: Option<RoutineDefinition>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let base = definition.unwrap_or_else(|| {
            let project = self.routines.project.clone();
            let folder = project
                .as_deref()
                .and_then(|id| self.find_project(id))
                .and_then(|project| project.folders.first().cloned());
            let route = match self.new_thread_route() {
                Start::Open(route, _) if supports_access(&route) => route,
                _ => self
                    .directory
                    .routes
                    .iter()
                    .find(|route| supports_access(route))
                    .cloned()
                    .unwrap_or(Route::CODEX_SUBSCRIPTION),
            };
            RoutineDefinition {
                steps: vec![],
                id: String::new(),
                revision: 0,
                title: String::new(),
                instructions: String::new(),
                enabled: true,
                archived: false,
                owner: self
                    .routines
                    .overview
                    .as_ref()
                    .map(|reply| reply.owner.clone())
                    .unwrap_or_default(),
                project,
                folder,
                checkout: RoutineCheckout::Folder,
                gate_command: None,
                gate_timeout_seconds: None,
                gate_authorized_by: None,
                schedule: None,
                event: None,
                primary: default_route(route),
                backup: None,
                continuing: false,
                updated_at: 0,
                updated_by: String::new(),
            }
        });
        self.routines.page = Page::Edit {
            routine: optional(base.id.clone()),
        };
        let draft = Draft::new(base, window, cx);
        self.show_routine_draft(draft, cx);
    }

    fn show_routine_draft(&mut self, draft: Draft, cx: &mut Context<Self>) {
        self.routines.draft = Some(draft);
        self.routines.preview.clear();
        self.routines.preview_for = None;
        self.routines.error = None;
        self.routines.notice = None;
        cx.notify();
    }

    pub(super) fn open_routine_key(&self) -> Option<DraftKey> {
        let Page::Edit { routine } = &self.routines.page else {
            return None;
        };
        self.routine_draft_key(routine.as_deref())
    }

    fn routine_draft_key(&self, routine: Option<&str>) -> Option<DraftKey> {
        Some(DraftKey {
            pairing: self.pairing.clone()?,
            project: self.routines.project.clone(),
            routine: routine.map(str::to_owned),
        })
    }

    /// Put an edited form aside when its screen is left. An untouched one has
    /// nothing to keep.
    pub(in crate::mobile) fn keep_routine_draft(&mut self, cx: &App) {
        let Some(mut draft) = self.routines.draft.take() else {
            return;
        };
        let Some(key) = self.open_routine_key() else {
            return;
        };
        if draft.contents(cx) != draft.opened_as {
            draft.choosing_backup = None;
            draft.restored = true;
            self.routines.drafts.keep(key, draft);
        }
    }

    pub(super) fn has_kept_draft(&self, routine: Option<&str>) -> bool {
        self.routine_draft_key(routine)
            .is_some_and(|key| self.routines.drafts.has(&key))
    }

    fn take_kept_draft(&mut self, routine: Option<&str>) -> Option<Draft> {
        let key = self.routine_draft_key(routine)?;
        self.routines.drafts.take(&key)
    }

    /// Whether the form on screen is on its way to the host, also when it was
    /// sent before the person left and came back.
    fn saving_open_routine(&self) -> bool {
        self.open_routine_key()
            .is_some_and(|key| self.routines.drafts.saving(&key))
    }

    fn discard_routine_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.routines.draft.take() else {
            return;
        };
        light_tap();
        if let Some(key) = self.open_routine_key() {
            self.routines.drafts.discard(&key);
        }
        let base = draft.base;
        self.start_routine_draft((!base.id.is_empty()).then_some(base), window, cx);
    }

    /// What Save did last and Save itself, below the form so both stay in
    /// view. A route picker covers the form and has no Save.
    pub(super) fn routine_editor_footer(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let draft = self.routines.draft.as_ref()?;
        if draft.choosing_backup.is_some() {
            return None;
        }
        let busy = self.routines.request.is_some() || self.saving_open_routine();
        let stale = self.newer_routine(draft).is_some();
        Some(
            column()
                .when_some(self.routines.error.clone(), |footer, error| {
                    footer.child(arcade::banner_dismiss(
                        palette,
                        Tone::Warning,
                        "ROUTINES",
                        error,
                        "dismiss-routines-error",
                        cx.listener(|app, _, _, cx| {
                            app.routines.error = None;
                            cx.notify();
                        }),
                        cx,
                    ))
                })
                .child(
                    arcade::primary_keycap(
                        button(
                            "save-routine",
                            if busy {
                                "Contacting the host…"
                            } else {
                                "Save routine"
                            },
                        ),
                        palette,
                    )
                    .w_full()
                    .disabled(busy || stale)
                    .on_click(cx.listener(|app, _, window, cx| app.submit_routine(window, cx))),
                ),
        )
    }

    /// The host's version when someone else saved it after this form opened.
    fn newer_routine(&self, draft: &Draft) -> Option<&RoutineDefinition> {
        self.routines
            .detail
            .as_ref()?
            .definitions
            .iter()
            .find(|definition| definition.id == draft.base.id)
            .filter(|definition| definition.revision != draft.base.revision)
    }

    fn submit_routine(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &self.routines.draft else {
            return;
        };
        match draft.definition(cx) {
            Ok(definition) => {
                window.blur(cx);
                self.request_routine(
                    RoutineRequest::Save {
                        definition: Box::new(definition),
                    },
                    Outcome::Save,
                    window,
                    cx,
                );
            }
            Err(error) => {
                self.routines.error = Some(error);
                cx.notify();
            }
        }
    }

    fn preview_routine(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &self.routines.draft else {
            return;
        };
        match draft.schedule(cx) {
            Ok(Some(schedule)) => {
                self.routines.preview.clear();
                self.routines.preview_for = Some(schedule.clone());
                window.blur(cx);
                self.request_routine(
                    RoutineRequest::Preview { schedule },
                    Outcome::Preview,
                    window,
                    cx,
                );
            }
            Ok(None) => {}
            Err(error) => {
                self.routines.error = Some(error);
                cx.notify();
            }
        }
    }

    pub(super) fn routine_editor(&self, palette: Palette, cx: &mut Context<Self>) -> gpui::Div {
        let Some(draft) = &self.routines.draft else {
            return column();
        };
        let busy = self.routines.request.is_some() || self.saving_open_routine();
        if let Some(backup) = draft.choosing_backup {
            return self.routine_route_picker(draft, backup, busy, palette, cx);
        }
        let mut view = column();
        let unconfirmed = self
            .open_routine_key()
            .is_some_and(|key| self.routines.drafts.unconfirmed(&key));
        if draft.restored || unconfirmed {
            view = view.child(
                actions()
                    .justify_between()
                    .child(note(
                        if unconfirmed {
                            "The host did not confirm the last save. Check the list before saving again."
                        } else {
                            "Unsaved draft"
                        },
                        palette,
                    ))
                    .child(
                        button("routine-discard-draft", "Discard")
                            .disabled(busy)
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.discard_routine_draft(window, cx);
                            })),
                    ),
            );
        }
        if let Some(latest) = self.newer_routine(draft) {
            let latest = latest.clone();
            view = view.child(
                arcade::card(palette)
                    .child(label("Another edit reached the host"))
                    .child(note(format!("Current version · {}", latest.title), palette))
                    .child(note(latest.instructions.clone(), palette))
                    .child(
                        button("routine-load-current", "Load host version")
                            .disabled(busy)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.start_routine_draft(Some(latest.clone()), window, cx);
                            })),
                    ),
            );
        }
        view.child(
            arcade::card(palette)
                .child(label("What should the agent do?"))
                .child(keyboard_on_tap(
                    Textarea::new(&draft.instructions),
                    draft.instructions.read(cx).focus_handle(cx),
                ))
                .child(label("Routine name"))
                .child(draft.title.view(cx)),
        )
        .child(arcade::section_rule(palette, "TRIGGERS", cx))
        .child(self.routine_triggers(draft, busy, palette, cx))
        .child(arcade::section_rule(palette, "WORKSPACE", cx))
        .child(self.routine_workspace(draft, palette, cx))
        .child(arcade::section_rule(palette, "AGENT", cx))
        .child(self.routine_agent(draft, false, palette, cx))
        .child(self.routine_agent(draft, true, palette, cx))
        .child(
            arcade::card(palette).child(label("Thread")).child(
                actions().children(
                    [(false, "Fresh"), (true, "Continuing")]
                        .into_iter()
                        .enumerate()
                        .map(|(index, (continuing, title))| {
                            let worktree_mode = draft.checkout == RoutineCheckout::Worktree;
                            choice(
                                ("routine-thread", index),
                                title,
                                (draft.continuing && !worktree_mode) == continuing,
                            )
                            .disabled(continuing && worktree_mode)
                            .on_click(cx.listener(
                                move |app, _, _, cx| {
                                    if let Some(draft) = app.routines.draft.as_mut() {
                                        draft.continuing = continuing;
                                        cx.notify();
                                    }
                                },
                            ))
                        }),
                ),
            ),
        )
    }

    fn routine_triggers(
        &self,
        draft: &Draft,
        busy: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let mut schedule = arcade::card(palette).child(label("Calendar")).child(
            actions().children(Frequency::OPTIONS.into_iter().enumerate().map(
                |(index, (frequency, title))| {
                    choice(
                        ("routine-frequency", index),
                        title,
                        draft.frequency == frequency,
                    )
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if let Some(draft) = app.routines.draft.as_mut() {
                            draft.frequency = frequency;
                            cx.notify();
                        }
                    }))
                },
            )),
        );
        if draft.frequency != Frequency::Manual {
            if draft.frequency == Frequency::Once {
                schedule = schedule.child(label("Date")).child(draft.date.view(cx));
            }
            if draft.frequency == Frequency::Weekly {
                schedule = schedule.child(label("Days")).child(actions().children(
                    WEEKDAYS.into_iter().enumerate().map(|(index, name)| {
                        choice(("routine-day", index), name, draft.weekdays[index]).on_click(
                            cx.listener(move |app, _, _, cx| {
                                if let Some(draft) = app.routines.draft.as_mut() {
                                    draft.weekdays[index] = !draft.weekdays[index];
                                    cx.notify();
                                }
                            }),
                        )
                    }),
                ));
            }
            schedule = if draft.frequency == Frequency::Interval {
                schedule
                    .child(label("Hours between runs"))
                    .child(draft.hours.view(cx))
            } else {
                schedule
                    .child(label("Time"))
                    .child(draft.clock.view(cx))
                    .child(label("Time zone"))
                    .child(draft.timezone.view(cx))
            };
            schedule = schedule
                .child(label("After the host wakes"))
                .child(
                    actions().children(
                        [(false, "Catch up once"), (true, "Skip missed")]
                            .into_iter()
                            .enumerate()
                            .map(|(index, (skip, title))| {
                                choice(("routine-missed", index), title, draft.skip_missed == skip)
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        if let Some(draft) = app.routines.draft.as_mut() {
                                            draft.skip_missed = skip;
                                            cx.notify();
                                        }
                                    }))
                            }),
                    ),
                )
                .child(
                    button("routine-preview", "Preview dates")
                        .disabled(busy)
                        .on_click(
                            cx.listener(|app, _, window, cx| app.preview_routine(window, cx)),
                        ),
                );
            if draft.schedule(cx).ok().flatten().as_ref() == self.routines.preview_for.as_ref()
                && self.routines.preview_for.is_some()
                && !busy
                && self.routines.error.is_none()
            {
                if self.routines.preview.is_empty() {
                    schedule = schedule.child(note("No upcoming dates.", palette));
                } else {
                    schedule = schedule.children(
                        self.routines
                            .preview
                            .iter()
                            .copied()
                            .map(|time| note(format_time(time), palette)),
                    );
                }
            }
        }
        let mut event = arcade::card(palette)
            .child(label("Event"))
            .child(
                actions().children([(false, "Off"), (true, "On")].into_iter().enumerate().map(
                    |(index, (enabled, name))| {
                        choice(("routine-event", index), name, draft.event == enabled).on_click(
                            cx.listener(move |app, _, _, cx| {
                                if let Some(draft) = app.routines.draft.as_mut() {
                                    draft.event = enabled;
                                    cx.notify();
                                }
                            }),
                        )
                    },
                )),
            );
        if draft.event {
            event = event
                .child(label("Source"))
                .child(draft.source.view(cx))
                .child(label("Event name"))
                .child(draft.name.view(cx))
                .child(label("Field matches · optional"))
                .child(draft.matches.view(cx));
        }
        column()
            .child(note(
                "You can run a routine anytime from its detail screen.",
                palette,
            ))
            .child(schedule)
            .child(event)
    }

    fn routine_workspace(
        &self,
        draft: &Draft,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let project = draft
            .project
            .as_deref()
            .and_then(|id| self.find_project(id));
        let mut projects = actions().child(
            choice("routine-no-project", "Host-wide", draft.project.is_none()).on_click(
                cx.listener(|app, _, window, cx| {
                    if let Some(draft) = app.routines.draft.as_mut() {
                        draft.project = None;
                        draft.checkout = RoutineCheckout::Folder;
                        draft.folder.set(String::new(), window, cx);
                        cx.notify();
                    }
                }),
            ),
        );
        for (index, project) in self.defined().iter().enumerate() {
            let id = project.id.clone();
            let folder = project
                .folders
                .first()
                .map(|path| path.display().to_string())
                .unwrap_or_default();
            projects = projects.child(
                choice(
                    ("routine-project", index),
                    project.name.clone(),
                    draft.project.as_ref() == Some(&id),
                )
                .on_click(cx.listener(move |app, _, window, cx| {
                    if let Some(draft) = app.routines.draft.as_mut() {
                        draft.project = Some(id.clone());
                        draft.folder.set(folder.clone(), window, cx);
                        cx.notify();
                    }
                })),
            );
        }
        let mut card = arcade::card(palette)
            .child(label("Project"))
            .child(projects)
            .child(label("Working folder"));
        if let Some(project) = project {
            let selected = draft.folder.text(cx);
            card = card.child(actions().children(project.folders.iter().enumerate().map(
                |(index, folder)| {
                    let path = folder.display().to_string();
                    choice(
                        ("routine-folder", index),
                        ox_desk_core::projects::folder_name(folder),
                        selected == path,
                    )
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if let Some(draft) = app.routines.draft.as_mut() {
                            draft.folder.set(path.clone(), window, cx);
                        }
                    }))
                },
            )));
        }
        let has_working_folder = optional(draft.folder.text(cx)).is_some();
        let checkout_note = if !has_working_folder && draft.checkout == RoutineCheckout::Worktree {
            "Isolated worktrees require a Git repository working folder — the host scratch folder is not a Git repository."
        } else if !has_working_folder {
            "Uses the non-Git host scratch folder. Enter a Git repository working folder above to enable per-run worktrees."
        } else if draft.checkout == RoutineCheckout::Worktree {
            "Provisions a fresh Git worktree under .worktrees/ for each run."
        } else {
            "Runs directly in the selected working folder."
        };
        let supports_gates = self.directory.routine_gates
            || draft.base.gate_command.is_some()
            || draft.base.checkout == RoutineCheckout::Worktree;
        let has_gate_command = optional(draft.gate_command.text(cx)).is_some();
        card.child(draft.folder.view(cx))
            .child(note(
                if draft.project.is_some() {
                    "Choose a folder in this project."
                } else {
                    "Leave blank to use the host’s scratch folder."
                },
                palette,
            ))
            .child(label("Checkout isolation"))
            .child(
                actions()
                    .child(
                        choice(
                            "routine-mobile-checkout-folder",
                            "Working folder",
                            draft.checkout == RoutineCheckout::Folder,
                        )
                        .on_click(cx.listener(|app, _, _, cx| {
                            if let Some(draft) = app.routines.draft.as_mut() {
                                draft.checkout = RoutineCheckout::Folder;
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        choice(
                            "routine-mobile-checkout-worktree",
                            "Worktree per run",
                            draft.checkout == RoutineCheckout::Worktree,
                        )
                        .disabled(!has_working_folder)
                        .on_click(cx.listener(|app, _, _, cx| {
                            if let Some(draft) = app.routines.draft.as_mut() {
                                draft.checkout = RoutineCheckout::Worktree;
                                draft.continuing = false;
                                cx.notify();
                            }
                        })),
                    ),
            )
            .child(note(checkout_note, palette))
            .when(supports_gates, |card| {
                card.child(label("Gate command · optional"))
                    .child(draft.gate_command.view(cx))
                    .when(has_gate_command, |card| {
                        card.child(label("Gate timeout (seconds)"))
                            .child(draft.gate_timeout_seconds.view(cx))
                    })
                    .child(note(
                        "Runs before starting the turn (60s default timeout; 0 disables the limit). Exit 0 proceeds; non-zero records Skipped by gate with zero model tokens.",
                        palette,
                    ))
            })
    }

    fn routine_agent(
        &self,
        draft: &Draft,
        backup: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let route = if backup {
            draft.backup.as_ref()
        } else {
            Some(&draft.primary)
        };
        let key = usize::from(backup);
        let mut card = arcade::card(palette)
            .child(label(if backup {
                "Backup agent · optional"
            } else {
                "Primary agent"
            }))
            .when_some(route, |card, route| {
                card.child(note(route.route.label(), palette))
            })
            .child(
                actions()
                    .child(
                        button(
                            ("routine-choose-agent", key),
                            if route.is_some() {
                                "Change agent"
                            } else {
                                "Choose agent"
                            },
                        )
                        .on_click(cx.listener(
                            move |app, _, window, cx| {
                                if let Some(draft) = app.routines.draft.as_mut() {
                                    let preferred = if backup {
                                        draft.backup.as_ref()
                                    } else {
                                        Some(&draft.primary)
                                    };
                                    app.route_picker.seed(
                                        preferred.map(|route| &route.route),
                                        window,
                                        cx,
                                    );
                                    draft.choosing_backup = Some(backup);
                                    cx.notify();
                                }
                            },
                        )),
                    )
                    .when(backup && route.is_some(), |row| {
                        row.child(button("routine-remove-backup", "Remove backup").on_click(
                            cx.listener(|app, _, window, cx| {
                                if let Some(draft) = app.routines.draft.as_mut() {
                                    draft.backup = None;
                                    draft.backup_model.set(String::new(), window, cx);
                                    cx.notify();
                                }
                            }),
                        ))
                    }),
            );
        if let Some(route) = route {
            let choices = Access::choices(route.route.runtime);
            card = card
                .child(label("Access"))
                .child(actions().children(choices.iter().copied().enumerate().map(
                    |(index, access)| {
                        choice(
                            ("routine-access", key * 10 + index),
                            access.label(),
                            route.access == access,
                        )
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if let Some(draft) = app.routines.draft.as_mut() {
                                let route = if backup {
                                    draft.backup.as_mut()
                                } else {
                                    Some(&mut draft.primary)
                                };
                                if let Some(route) = route {
                                    route.access = access;
                                    cx.notify();
                                }
                            }
                        }))
                    },
                )))
                .child(note(route.access.description(), palette))
                .child(label("Model override · optional"))
                .child(if backup {
                    draft.backup_model.view(cx)
                } else {
                    draft.model.view(cx)
                });
        }
        card
    }

    fn routine_route_picker(
        &self,
        draft: &Draft,
        backup: bool,
        busy: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        use super::super::route_selector::{ActionMode, RouteCallback};
        let current = if backup {
            draft.backup.as_ref()
        } else {
            Some(&draft.primary)
        };
        let selected = current
            .map(|route| vec![route.route.clone()])
            .unwrap_or_default();
        let routes: Vec<_> = self
            .directory
            .routes
            .iter()
            .filter(|route| supports_access(route))
            .cloned()
            .collect();
        let callback: RouteCallback = Rc::new(move |app, route, window, cx| {
            if let Some(draft) = app.routines.draft.as_mut() {
                if backup {
                    draft.backup = Some(default_route(route));
                    draft.backup_model.set(String::new(), window, cx);
                } else {
                    draft.primary = default_route(route);
                    draft.model.set(String::new(), window, cx);
                }
                draft.choosing_backup = None;
                window.blur(cx);
                cx.notify();
            }
        });
        column()
            .child(
                actions()
                    .justify_between()
                    .child(label(if backup {
                        "Choose backup agent"
                    } else {
                        "Choose primary agent"
                    }))
                    .child(
                        button("routine-close-picker", "Close").on_click(cx.listener(
                            |app, _, window, cx| {
                                app.close_routine_picker(window, cx);
                            },
                        )),
                    ),
            )
            .child(arcade::card(palette).child(self.route_selector(
                "routine-route-picker",
                &routes,
                current.map(|route| &route.route),
                &selected,
                ActionMode::SelectSingle,
                busy,
                "No agents available on this host.",
                callback,
                cx,
            )))
    }

    pub(super) fn close_routine_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(draft) = self.routines.draft.as_mut()
            && draft.choosing_backup.take().is_some()
        {
            window.blur(cx);
            cx.notify();
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_gate_timeout_seconds;

    #[test]
    fn parse_gate_timeout_seconds_accepts_blank_zero_and_positive_integers() {
        assert_eq!(parse_gate_timeout_seconds(None), Ok(None));
        assert_eq!(parse_gate_timeout_seconds(Some("   ")), Ok(None));
        assert_eq!(parse_gate_timeout_seconds(Some("0")), Ok(Some(0)));
        assert_eq!(parse_gate_timeout_seconds(Some(" 300 ")), Ok(Some(300)));
        assert!(parse_gate_timeout_seconds(Some("-5")).is_err());
        assert!(parse_gate_timeout_seconds(Some("abc")).is_err());
    }
}
