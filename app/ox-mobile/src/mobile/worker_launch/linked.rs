use super::{Mobile, Screen, WorkerForm, button, column, modes};
use crate::{
    arcade::{self, Palette, Tone},
    keyboard_on_tap, remote, worker_launch,
};
use gpui::{
    AppContext as _, Context, Focusable as _, FontWeight, IntoElement, ParentElement as _,
    Styled as _, Task, Window, div, prelude::FluentBuilder as _, rgb,
};
use gpui_component::{Disableable as _, Selectable as _, input::Textarea};
use ox_desk_core::{
    modes::Level,
    origin::{WorkerMode, WorkerNeeds},
    runtime::Route,
};
use std::io;
use uuid::Uuid;

const OLDER_HOST: &str =
    "This host does not list linked worker hosts. Update OX on the host, then try again.";

mod hardware;

pub(super) struct LinkedForm {
    pub review: worker_launch::Review,
    target: Option<worker_launch::Target>,
    route: Option<Route>,
    permission: Level,
    mode: WorkerMode,
    hardware_open: bool,
    partial_dismissed: bool,
    _load: Option<Task<()>>,
}

impl Default for LinkedForm {
    fn default() -> Self {
        Self {
            review: worker_launch::Review::default(),
            target: None,
            route: None,
            permission: Level::Read,
            mode: WorkerMode::Session,
            hardware_open: false,
            partial_dismissed: false,
            _load: None,
        }
    }
}

impl LinkedForm {
    fn clear_selection(&mut self) {
        self.target = None;
        self.route = None;
        self.mode = WorkerMode::Session;
    }

    pub(super) fn invalidate_inventory(&mut self) {
        self.review.clear_inventory();
        self.clear_selection();
        self._load = None;
    }

    pub(super) fn clear_hardware(&mut self) {
        self.set_needs(WorkerNeeds::default());
        self.hardware_open = false;
    }

    fn set_needs(&mut self, needs: WorkerNeeds) -> bool {
        if !self.review.set_needs(needs) {
            return false;
        }
        self.clear_selection();
        true
    }

    pub(super) fn choice(&self) -> Option<worker_launch::Choice> {
        let (snapshot, inventory) = self.review.snapshot()?;
        let target = self.target.as_ref()?;
        let route = self.route.as_ref()?;
        inventory
            .choices(target, self.review.needs())
            .contains(route)
            .then(|| {
                let ceiling = inventory.ceiling(target, Some(route), self.review.needs());
                worker_launch::Choice {
                    snapshot,
                    target: target.clone(),
                    route: route.clone(),
                    permission: self.permission.min(ceiling).for_runtime(route.runtime),
                    mode: self.mode,
                    needs: self.review.needs().cloned(),
                }
            })
    }
}

impl Mobile {
    pub(super) fn supports_worker_hardware(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| worker_launch::supports_hardware(&session.caps))
    }

    pub(super) fn supports_linked_placement(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.caps.iter().any(|cap| cap == "worker_placement"))
    }

    pub(super) fn editable_worker_form(&mut self) -> Option<&mut WorkerForm> {
        let binding = self.worker_binding()?;
        self.worker_form.as_mut().filter(|form| {
            self.screen == Screen::WorkerLaunch
                && form.submission.is_none()
                && form.binding == binding
        })
    }

    pub(super) fn load_linked_placement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.supports_linked_placement() || self.ready_worker_parent().is_none() {
            return;
        }
        let Some((client, scope)) = self.client.clone().zip(self.scope.clone()) else {
            return;
        };
        let Some(form) = self.editable_worker_form() else {
            return;
        };
        if form
            .linked
            .as_ref()
            .is_some_and(|form| form.review.loading())
        {
            return;
        }
        let binding = form.binding.clone();
        let linked = form.linked.get_or_insert_with(LinkedForm::default);
        linked.clear_selection();
        let generation = linked.review.begin();
        let task = cx.background_spawn(async move {
            remote::worker_hosts(
                client,
                scope.project,
                &format!("mobile-worker-hosts-{generation}"),
                OLDER_HOST,
                worker_launch::INVENTORY_UNAVAILABLE,
            )
            .map_err(|error| {
                if error.kind() == io::ErrorKind::Unsupported {
                    OLDER_HOST.to_owned()
                } else {
                    worker_launch::INVENTORY_UNAVAILABLE.to_owned()
                }
            })
            .and_then(worker_launch::Inventory::read)
        });
        linked._load = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |app, _, cx| {
                let Some(form) = app
                    .editable_worker_form()
                    .filter(|form| form.binding == binding)
                    .and_then(|form| form.linked.as_mut())
                else {
                    return;
                };
                if form.review.finish(generation, result) {
                    cx.notify();
                }
            });
        }));
        form.error = None;
        cx.notify();
    }

    fn return_to_local_worker_form(&mut self, cx: &mut Context<Self>) {
        let preferred = self
            .worker_form
            .as_ref()
            .and_then(|form| form.local_route.as_ref())
            .or_else(|| self.scope.as_ref().map(|scope| &scope.route));
        let Some(route) = worker_launch::local_route(&self.directory.routes, preferred).cloned()
        else {
            return;
        };
        if let Some(form) = self.editable_worker_form() {
            if form.local_route.as_ref() != Some(&route) {
                form.local_route = Some(route);
                form.mode = WorkerMode::Session;
            }
            form.linked = None;
            form.error = None;
            cx.notify();
        }
    }

    pub(super) fn open_placement_workers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen != Screen::WorkerLaunch {
            return;
        }
        let Some(binding) = self.worker_binding() else {
            return;
        };
        if self.worker_form.as_ref().is_some_and(|form| {
            form.binding == binding
                && form
                    .submission
                    .as_ref()
                    .is_some_and(|submission| submission.lists_worker(form.linked.is_some()))
        }) {
            // A worker that already ended is listed only under History.
            let counts = self.worker_counts();
            self.worker_history = counts.total() > 0 && counts.active == 0;
            self.linked_workers_owner = Some(binding);
            self.navigate(Screen::LinkedWorkers, window, cx);
        }
    }

    fn select_worker_target(
        &mut self,
        snapshot: Uuid,
        target: worker_launch::Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(linked) = self
            .editable_worker_form()
            .and_then(|form| form.linked.as_mut())
            && linked.target.as_ref() != Some(&target)
            && linked
                .review
                .snapshot()
                .is_some_and(|(current, inventory)| {
                    current == snapshot
                        && !inventory.choices(&target, linked.review.needs()).is_empty()
                })
        {
            let ceiling = linked
                .review
                .snapshot()
                .map(|(_, inventory)| inventory.ceiling(&target, None, linked.review.needs()))
                .unwrap_or(Level::Read);
            linked.target = Some(target);
            linked.route = None;
            linked.mode = WorkerMode::Session;
            linked.permission = linked.permission.min(ceiling);
            self.route_picker.seed(None, window, cx);
            cx.notify();
        }
    }

    pub(super) fn linked_placement_screen(
        &self,
        form: &WorkerForm,
        linked: &LinkedForm,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = Palette::get(cx);
        let mut view = column()
            .child(
                arcade::card(p)
                    .child(arcade::eyebrow(p, Tone::Accent, "WORKER DESTINATION", cx))
                    .when(
                        worker_launch::routes(&self.directory.routes)
                            .next()
                            .is_some(),
                        |card| {
                            card.child(
                                button("choose-parent-worker-host", "Run on this host instead")
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        app.return_to_local_worker_form(cx)
                                    })),
                            )
                        },
                    ),
            )
            .child(arcade::section_rule(p, "TASK", cx))
            .child(arcade::card(p).child(keyboard_on_tap(
                Textarea::new(&form.task),
                form.task.read(cx).focus_handle(cx),
            )));
        if linked.review.loading() {
            return view.child(arcade::banner(
                p,
                Tone::Accent,
                "CHECKING",
                "Checking linked hosts…",
                cx,
            ));
        }
        view = view.child(
            button("refresh-linked-worker-hosts", "Check linked hosts")
                .disabled(!self.supports_linked_placement() || self.ready_worker_parent().is_none())
                .on_click(cx.listener(|app, _, window, cx| app.load_linked_placement(window, cx))),
        );
        if let Some(Err(error)) = &linked.review.result {
            return view.child(arcade::banner_dismiss(
                p,
                Tone::Error,
                "LINKED HOSTS",
                error.clone(),
                "dismiss-linked-hosts-error",
                cx.listener(|app, _, _, cx| {
                    if let Some(linked) = app
                        .worker_form
                        .as_mut()
                        .and_then(|form| form.linked.as_mut())
                        && matches!(linked.review.result, Some(Err(_)))
                    {
                        linked.review.result = None;
                    }
                    cx.notify();
                }),
                cx,
            ));
        }
        let Some((snapshot, inventory)) = linked.review.snapshot() else {
            return view;
        };
        if let Some(reading) = inventory
            .parent_resources
            .as_ref()
            .map(crate::host_status::resource_summary)
            .filter(|reading| !reading.is_empty())
        {
            view = view.child(
                div()
                    .text_sm()
                    .text_color(rgb(p.muted))
                    .child(format!("Current host · {reading}")),
            );
        }
        if inventory.incomplete && !linked.partial_dismissed {
            view = view.child(arcade::banner_dismiss(
                p,
                Tone::Warning,
                "PARTIAL CHECK",
                "Some linked hosts could not be checked.",
                "dismiss-linked-hosts-partial",
                cx.listener(|app, _, _, cx| {
                    if let Some(linked) = app
                        .worker_form
                        .as_mut()
                        .and_then(|form| form.linked.as_mut())
                    {
                        linked.partial_dismissed = true;
                    }
                    cx.notify();
                }),
                cx,
            ));
        }
        if self.supports_worker_hardware() {
            view = view.child(self.worker_hardware_controls(linked, snapshot, inventory, cx));
        }
        if inventory.destinations.is_empty()
            && inventory.named_placements.is_empty()
            && !inventory.incomplete
        {
            return view.child(arcade::banner(
                p,
                Tone::Muted,
                "NO LINKED HOSTS",
                "This host has no linked worker hosts.",
                cx,
            ));
        }
        let needs = linked.review.needs();
        if needs.is_some()
            && !inventory
                .destinations
                .iter()
                .any(|row| row.unavailable.is_none() && row.matches_hardware(needs))
        {
            return view.child(arcade::banner(
                p,
                Tone::Warning,
                "NO MATCH",
                "No available linked hosts match these requirements. Change the requirements or check hosts again.",
                cx,
            ));
        }
        view = view.child(arcade::section_rule(p, "RUN ON", cx));
        if needs.is_none() && !inventory.named_placements.is_empty() {
            view = view.child(
                arcade::card(p).children(inventory.named_placements.iter().enumerate().map(
                    |(index, (rule, selector))| {
                        let target = worker_launch::Target::Placement(rule.clone());
                        let available = !inventory.placement_routes(rule).is_empty();
                        let description = if !available {
                            format!("{rule} · {selector} · No available host")
                        } else if inventory.background_placement.as_ref() == Some(rule) {
                            format!("{rule} · {selector} · Background preference")
                        } else {
                            format!("{rule} · {selector}")
                        };
                        button(("worker-placement-rule", index), description)
                            .w_full()
                            .disabled(!available)
                            .selected(linked.target.as_ref() == Some(&target))
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.select_worker_target(snapshot, target.clone(), window, cx);
                            }))
                    },
                )),
            );
        }
        view = view.child(
            arcade::card(p).children(
                inventory
                    .destinations
                    .iter()
                    .filter(|row| row.matches_hardware(needs))
                    .enumerate()
                    .map(|(index, row)| {
                        let target = worker_launch::Target::Host(row.id);
                        let name = match row.unavailable {
                            Some(reason) => format!("{} · {reason}", row.name),
                            None => row.name.clone(),
                        };
                        let reading = row
                            .resources
                            .as_ref()
                            .filter(|_| row.unavailable.is_none())
                            .map(crate::host_status::resource_summary)
                            .filter(|reading| !reading.is_empty());
                        column()
                            .child(
                                button(("linked-worker-host", index), name)
                                    .w_full()
                                    .disabled(row.unavailable.is_some())
                                    .selected(linked.target.as_ref() == Some(&target))
                                    .on_click(cx.listener(move |app, _, window, cx| {
                                        app.select_worker_target(
                                            snapshot,
                                            target.clone(),
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .when_some(reading, |view, reading| {
                                view.child(div().text_sm().text_color(rgb(p.muted)).child(reading))
                            })
                    }),
            ),
        );

        let Some(target) = linked.target.clone() else {
            return view;
        };
        let name = match &target {
            worker_launch::Target::Host(id) => {
                inventory.destination(*id).map(|host| host.name.clone())
            }
            worker_launch::Target::Placement(rule) => inventory
                .named_placements
                .get(rule)
                .map(|selector| format!("{rule} · {selector}")),
        };
        let Some(name) = name else {
            return view;
        };
        let routes = inventory.choices(&target, needs);
        let accessibility_label = format!("Start worker on {name}");
        let selected: Vec<Route> = linked.route.clone().into_iter().collect();
        let on_pick: super::RouteCallback = std::rc::Rc::new(move |app, route, _, cx| {
            if let Some(linked) = app
                .editable_worker_form()
                .and_then(|form| form.linked.as_mut())
                && linked.target.as_ref() == Some(&target)
                && let Some(ceiling) = linked
                    .review
                    .snapshot()
                    .filter(|(current, inventory)| {
                        *current == snapshot
                            && inventory
                                .choices(&target, linked.review.needs())
                                .contains(&route)
                    })
                    .map(|(_, inventory)| {
                        inventory.ceiling(&target, Some(&route), linked.review.needs())
                    })
            {
                let supported = linked.permission.min(ceiling).for_runtime(route.runtime);
                linked.permission = supported;
                linked.route = Some(route);
                linked.mode = WorkerMode::Session;
                cx.notify();
            }
        });
        view = view.child(self.route_selector(
            "worker-linked",
            &routes,
            linked.route.as_ref(),
            &selected,
            super::ActionMode::SelectSingle,
            false,
            "No supported worker routes on this host.",
            on_pick,
            cx,
        ));
        let Some(choice) = linked.choice() else {
            return view;
        };
        let ceiling = inventory.ceiling(&choice.target, Some(&choice.route), needs);
        let levels: Vec<Level> = Level::ALL
            .into_iter()
            .filter(|&level| level == level.for_runtime(choice.route.runtime) && level <= ceiling)
            .collect();
        let permission = choice.permission.label(choice.route.runtime);
        view.child(arcade::section_rule(p, "RUN AS", cx))
            .child(
                arcade::card(p).child(div().flex().flex_wrap().gap_2().children(
                    modes(choice.route.runtime)
                        .enumerate()
                        .map(|(index, (mode, label))| {
                            let rendered = choice.clone();
                            button(("linked-worker-mode", index), label)
                                .selected(mode == rendered.mode)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    if let Some(linked) = app
                                        .editable_worker_form()
                                        .and_then(|form| form.linked.as_mut())
                                        && linked.choice().as_ref() == Some(&rendered)
                                    {
                                        linked.mode = mode;
                                        cx.notify();
                                    }
                                }))
                        }),
                )),
            )
            .child(arcade::section_rule(p, "PERMISSIONS", cx))
            .child(
                arcade::card(p)
                    .child(div().flex().flex_wrap().gap_2().children(
                        levels.into_iter().enumerate().map(|(index, level)| {
                            let rendered = choice.clone();
                            let label = level.label(choice.route.runtime);
                            button(("linked-worker-permission", index), label)
                                .selected(level == rendered.permission)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    if let Some(linked) = app
                                        .editable_worker_form()
                                        .and_then(|form| form.linked.as_mut())
                                        && linked.choice().as_ref() == Some(&rendered)
                                    {
                                        arcade::haptics::trigger(if level == Level::Yolo {
                                            arcade::haptics::Haptic::Warning
                                        } else {
                                            arcade::haptics::Haptic::Light
                                        });
                                        linked.permission = level;
                                        cx.notify();
                                    }
                                }))
                        }),
                    ))
                    .when(choice.permission == Level::Yolo, |card| {
                        card.child(arcade::banner(
                            p,
                            Tone::Warning,
                            "YOLO",
                            "This linked worker will run without permission prompts.",
                            cx,
                        ))
                    }),
            )
            .child(self.worker_options_card(form, &choice.route, cx))
            .child(
                arcade::card(p)
                    .border_color(rgb(p.accent))
                    .child(arcade::eyebrow(p, Tone::Accent, "LAUNCH SUMMARY", cx))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.fg))
                            .child(format!("{name} · {} · {permission}", choice.route.label())),
                    )
                    .when_some(choice.needs.as_ref(), |card, needs| {
                        card.child(arcade::status_pill(
                            p,
                            Tone::Accent,
                            format!("REQUIRES {}", hardware::summary(needs)),
                            cx,
                        ))
                    })
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(p.muted))
                            .child(
                                "OX sends the task and a project snapshot to this host. The snapshot can include current working changes. The source host may also include a project memory brief.",
                            ),
                    ),
            )
            .child(
                arcade::primary_keycap(button("submit-linked-worker", "Start worker"), p)
                    .accessibility_label(accessibility_label)
                    .disabled(
                        !self.supports_linked_placement()
                            || self.ready_worker_parent().is_none()
                            || form.task.read(cx).value().trim().is_empty(),
                    )
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.submit_worker(Some(&choice), window, cx);
                    })),
            )
    }
}
