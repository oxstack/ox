use super::{Mobile, Screen, Submission, WorkerForm, button, column, modes};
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
    host: Option<Uuid>,
    route: Option<Route>,
    mode: WorkerMode,
    hardware_open: bool,
    _load: Option<Task<()>>,
}

impl Default for LinkedForm {
    fn default() -> Self {
        Self {
            review: worker_launch::Review::default(),
            host: None,
            route: None,
            mode: WorkerMode::Session,
            hardware_open: false,
            _load: None,
        }
    }
}

impl LinkedForm {
    fn clear_selection(&mut self) {
        self.host = None;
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
        let host = self.host?;
        let route = self.route.as_ref()?;
        inventory
            .matching_destination(host, self.review.needs())?
            .routes
            .contains(route)
            .then(|| worker_launch::Choice {
                snapshot,
                host,
                route: route.clone(),
                mode: self.mode,
                needs: self.review.needs().cloned(),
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
                && form.linked.is_some()
                && matches!(
                    form.submission,
                    Some(Submission::PreparingLinked | Submission::Unknown)
                )
        }) {
            self.linked_workers_owner = Some(binding);
            self.navigate(Screen::LinkedWorkers, window, cx);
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
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(arcade::eyebrow(p, Tone::Accent, "LINKED WORKER", cx))
                            .child(arcade::status_pill(p, Tone::Accent, "LINKED HOST", cx)),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(p.muted))
                            .child("Run on a linked host"),
                    )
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
            return view.child(arcade::banner(
                p,
                Tone::Danger,
                "LINKED HOSTS",
                error.clone(),
                cx,
            ));
        }
        let Some((snapshot, inventory)) = linked.review.snapshot() else {
            return view;
        };
        if inventory.incomplete {
            view = view.child(arcade::banner(
                p,
                Tone::Warning,
                "PARTIAL CHECK",
                "Some linked hosts could not be checked.",
                cx,
            ));
        }
        if self.supports_worker_hardware() {
            view = view.child(self.worker_hardware_controls(linked, snapshot, inventory, cx));
        }
        if inventory.destinations.is_empty() && !inventory.incomplete {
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
        view = view
            .child(arcade::section_rule(p, "DESTINATION HOST", cx))
            .child(
                arcade::card(p).children(
                    inventory
                        .destinations
                        .iter()
                        .filter(|row| row.matches_hardware(needs))
                        .enumerate()
                        .map(|(index, row)| {
                            let id = row.id;
                            let name = match row.unavailable {
                                Some(reason) => format!("{} · {reason}", row.name),
                                None => row.name.clone(),
                            };
                            button(("linked-worker-host", index), name)
                                .w_full()
                                .disabled(row.unavailable.is_some())
                                .selected(linked.host == Some(id))
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    if let Some(linked) = app
                                        .editable_worker_form()
                                        .and_then(|form| form.linked.as_mut())
                                        && linked.review.snapshot().is_some_and(
                                            |(current, inventory)| {
                                                current == snapshot
                                                    && inventory
                                                        .matching_destination(
                                                            id,
                                                            linked.review.needs(),
                                                        )
                                                        .is_some()
                                            },
                                        )
                                        && linked.host != Some(id)
                                    {
                                        linked.host = Some(id);
                                        linked.route = None;
                                        linked.mode = WorkerMode::Session;
                                        cx.notify();
                                    }
                                }))
                        }),
                ),
            );

        let Some(host) = linked
            .host
            .and_then(|id| inventory.matching_destination(id, needs))
        else {
            return view;
        };
        let id = host.id;
        view = view
            .child(arcade::section_rule(p, "MODEL ROUTE", cx))
            .child(
                arcade::card(p).children(host.routes.iter().cloned().enumerate().map(
                    |(index, route)| {
                        let selected = linked.route.as_ref() == Some(&route);
                        let cartridge = arcade::cartridge_for_route(&route);
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(arcade::cartridge(p, cartridge, selected))
                            .child(
                                button(("linked-worker-route", index), route.label())
                                    .flex_1()
                                    .selected(selected)
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        if let Some(linked) = app
                                            .editable_worker_form()
                                            .and_then(|form| form.linked.as_mut())
                                            && linked.host == Some(id)
                                            && linked.review.snapshot().is_some_and(
                                                |(current, inventory)| {
                                                    current == snapshot
                                                        && inventory
                                                            .matching_destination(
                                                                id,
                                                                linked.review.needs(),
                                                            )
                                                            .is_some_and(|host| {
                                                                host.routes.contains(&route)
                                                            })
                                                },
                                            )
                                        {
                                            linked.route = Some(route.clone());
                                            linked.mode = WorkerMode::Session;
                                            cx.notify();
                                        }
                                    })),
                            )
                    },
                )),
            );
        let Some(choice) = linked.choice() else {
            return view;
        };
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
            .child(
                arcade::card(p)
                    .border_color(rgb(p.accent))
                    .child(arcade::eyebrow(p, Tone::Accent, "LAUNCH SUMMARY", cx))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.fg))
                            .child(format!("{} · {} · Read", host.name, choice.route.label())),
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
                arcade::primary_keycap(button("submit-linked-worker", "Start on linked host"), p)
                    .accessibility_label(format!("Start worker on {}", host.name))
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
