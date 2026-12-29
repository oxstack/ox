use super::{
    Mobile, Screen, button, column,
    route_selector::{ActionMode, RouteCallback},
    scroll,
};
use crate::{
    arcade::{self, Palette, Tone},
    keyboard_on_tap, remote,
    session_usage::Binding,
    worker_launch,
};
use gpui::{
    AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Styled as _,
    Subscription, Window, div, prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{
    Disableable as _, Selectable as _,
    input::{Input, InputState, Textarea, TextareaState},
};
use gpui_mobile::KeyboardType;
use ox_desk_core::{
    host_protocol::WorktreeInfo,
    links::LinkEvent,
    modes::{Level, ModeRequest},
    origin::WorkerMode,
    runtime::{Route, Runtime},
    store::Connection,
};
use std::rc::Rc;

mod linked;

#[derive(Clone)]
enum Submission {
    Waiting {
        request: String,
        target: Option<worker_launch::Target>,
    },
    Complete,
    /// The host holds the worker until a person answers its request.
    NeedsApproval,
    PreparingLinked,
    Unknown,
}

impl Submission {
    /// Whether the Workers screen has, or will have, this worker. A local
    /// request the host never confirmed may not exist at all.
    fn lists_worker(&self, linked: bool) -> bool {
        match self {
            Self::Complete => true,
            Self::PreparingLinked | Self::Unknown => linked,
            Self::Waiting { .. } | Self::NeedsApproval => false,
        }
    }
}

pub(super) struct WorkerForm {
    binding: Binding,
    local_route: Option<Route>,
    task: Entity<TextareaState>,
    _input: Subscription,
    checkout: Entity<InputState>,
    _checkout_input: Subscription,
    worktrees: Vec<WorktreeInfo>,
    max_minutes: Entity<InputState>,
    _max_minutes_input: Subscription,
    subscription_model: Entity<InputState>,
    _subscription_model_input: Subscription,
    mode: WorkerMode,
    permission: ModeRequest,
    linked: Option<linked::LinkedForm>,
    submission: Option<Submission>,
    error: Option<String>,
}

impl Mobile {
    fn ready_worker_parent(&self) -> Option<Binding> {
        let binding = self.worker_binding()?;
        let store = self
            .store()
            .filter(|store| store.state() == &Connection::Ready)?;
        store
            .transcript(binding.thread())
            .filter(|transcript| transcript.is_ready())?;
        Some(binding)
    }

    fn initial_worker_placement(&self) -> Option<worker_launch::Placement<'_>> {
        worker_launch::initial_placement(
            &self.directory.routes,
            self.scope.as_ref().map(|scope| &scope.route),
            self.supports_linked_placement(),
        )
    }

    pub(super) fn can_start_worker(&self) -> bool {
        self.ready_worker_parent().is_some()
            && worker_launch::initial_placement(
                &self.directory.routes,
                None,
                self.supports_linked_placement(),
            )
            .is_some()
    }

    pub(super) fn open_worker_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen != Screen::Conversation {
            return;
        }
        let Some((binding, placement)) = self
            .ready_worker_parent()
            .zip(self.initial_worker_placement())
        else {
            return;
        };
        let (route, linked) = match placement {
            worker_launch::Placement::Local(route) => (Some(route.clone()), None),
            worker_launch::Placement::Linked => (None, Some(linked::LinkedForm::default())),
        };
        if self.worker_form.as_ref().is_none_or(|form| {
            form.binding != binding
                || matches!(
                    form.submission,
                    Some(
                        Submission::Complete
                            | Submission::NeedsApproval
                            | Submission::PreparingLinked
                    )
                )
        }) {
            let task = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(3, 8)
                    .placeholder("What should the worker do?")
            });
            let input = cx.subscribe_in(&task, window, |_, _, event, window, cx| {
                super::keyboard(event, window, cx);
                cx.notify();
            });
            let checkout = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Current project folder (or pick a worktree)")
            });
            let checkout_input = cx.subscribe_in(&checkout, window, |_, _, event, window, cx| {
                super::keyboard(event, window, cx);
                cx.notify();
            });
            let max_minutes = cx.new(|cx| {
                InputState::new(window, cx).placeholder("Time limit in minutes (1–10080)")
            });
            let max_minutes_input =
                cx.subscribe_in(&max_minutes, window, |_, _, event, window, cx| {
                    super::keyboard_for(KeyboardType::NumberPad, event, window, cx);
                    cx.notify();
                });
            let subscription_model = cx.new(|cx| {
                InputState::new(window, cx).placeholder("Account model ID (e.g. claude-sonnet-4-6)")
            });
            let subscription_model_input =
                cx.subscribe_in(&subscription_model, window, |_, _, event, window, cx| {
                    super::keyboard(event, window, cx);
                    cx.notify();
                });
            let worktrees_binding = binding.clone();
            self.worker_form = Some(WorkerForm {
                binding,
                local_route: route,
                task,
                _input: input,
                checkout,
                _checkout_input: checkout_input,
                worktrees: Vec::new(),
                max_minutes,
                _max_minutes_input: max_minutes_input,
                subscription_model,
                _subscription_model_input: subscription_model_input,
                mode: WorkerMode::Session,
                permission: ModeRequest::Inherit,
                linked,
                submission: None,
                error: None,
            });
            if self.directory.support.worktrees
                && let Some((client, scope)) = self.client.clone().zip(self.scope.clone())
            {
                let task =
                    cx.background_spawn(async move { remote::worktrees(client, scope.project) });
                cx.spawn_in(window, async move |view, cx| {
                    if let Ok(worktrees) = task.await {
                        let _ = view.update_in(cx, |app, _, cx| {
                            if let Some(form) = app
                                .worker_form
                                .as_mut()
                                .filter(|form| form.binding == worktrees_binding)
                            {
                                form.worktrees = worktrees;
                                cx.notify();
                            }
                        });
                    }
                })
                .detach();
            }
        } else if let Some(form) = self.worker_form.as_mut()
            && form.submission.is_none()
        {
            // Reopening the form keeps the task and linked placement, but
            // requires another look at the destinations before submitting.
            if let Some(linked) = &mut form.linked {
                linked.invalidate_inventory();
            } else {
                form.linked = linked;
            }
            if form.local_route.as_ref().is_none_or(|selected| {
                !worker_launch::routes(&self.directory.routes).any(|offered| offered == selected)
            }) {
                form.local_route = route;
                form.mode = WorkerMode::Session;
            }
        }
        self.interrupt_tap();
        let initial_route = self
            .worker_form
            .as_ref()
            .and_then(|form| form.local_route.clone());
        self.route_picker.seed(initial_route.as_ref(), window, cx);
        self.navigate(Screen::WorkerLaunch, window, cx);
    }

    pub(super) fn worker_reply(&self, events: &[LinkEvent]) -> Option<worker_launch::Reply> {
        let form = self.worker_form.as_ref()?;
        let Submission::Waiting { request, target } = form.submission.as_ref()? else {
            return None;
        };
        // This receiver belongs to the same subscription that sent the
        // request. Replacement marks pending work unknown before the new
        // receiver starts, even if another thread now owns the view.
        events
            .iter()
            .find_map(|event| worker_launch::reply(request, target.as_ref(), event))
    }

    pub(super) fn finish_worker(&mut self, reply: worker_launch::Reply) {
        let Some(form) = self.worker_form.as_mut() else {
            return;
        };
        form.submission = match reply {
            worker_launch::Reply::Accepted => Some(Submission::Complete),
            worker_launch::Reply::PreparingLinked => Some(Submission::PreparingLinked),
            worker_launch::Reply::NeedsApproval => Some(Submission::NeedsApproval),
            worker_launch::Reply::Unknown => Some(Submission::Unknown),
            worker_launch::Reply::Refused(error) => {
                if let Some(linked) = &mut form.linked {
                    linked.invalidate_inventory();
                    form.error = Some(error);
                } else {
                    form.error = Some(error);
                }
                None
            }
        };
    }

    pub(super) fn worker_connection_replaced(&mut self) {
        let hardware_supported = self.supports_worker_hardware();
        if let Some(form) = self.worker_form.as_mut() {
            if matches!(form.submission, Some(Submission::Waiting { .. })) {
                form.submission = Some(Submission::Unknown);
            } else if form.submission.is_none()
                && let Some(linked) = &mut form.linked
            {
                linked.invalidate_inventory();
                if !hardware_supported {
                    linked.clear_hardware();
                }
            }
        }
    }

    fn submit_worker(
        &mut self,
        choice: Option<&worker_launch::Choice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = self.worker_form.as_ref() else {
            return;
        };
        if self.screen != Screen::WorkerLaunch
            || form.submission.is_some()
            || self.ready_worker_parent().as_ref() != Some(&form.binding)
        {
            return;
        }
        let task = form.task.read(cx).value();
        let checkout = form.checkout.read(cx).value().to_string();
        let max_minutes = form.max_minutes.read(cx).value().to_string();
        let subscription_model = form.subscription_model.read(cx).value().to_string();
        let parent_is_yolo = self.store().is_some_and(|store| {
            store.applied_ceiling(Some(form.binding.thread())) == Some(Level::Yolo)
                || store
                    .displayed_access(Some(form.binding.thread()))
                    .is_some_and(ox_desk_core::runtime::Access::bypasses_permissions)
        });
        let request = match (&form.linked, choice) {
            (None, None) => {
                let Some(route) = &form.local_route else {
                    return;
                };
                let yolo_confirmed = form.permission == ModeRequest::Level(Level::Yolo)
                    || (form.permission == ModeRequest::Inherit && parent_is_yolo);
                worker_launch::LaunchOptions::parse(
                    &checkout,
                    &max_minutes,
                    &subscription_model,
                    route,
                )
                .and_then(|options| {
                    worker_launch::start_with_options(
                        form.binding.thread(),
                        route,
                        &self.directory.routes,
                        task.as_ref(),
                        form.mode,
                        form.permission,
                        yolo_confirmed,
                        &options,
                    )
                })
            }
            (Some(linked), Some(choice))
                if self.supports_linked_placement() && linked.choice().as_ref() == Some(choice) =>
            {
                worker_launch::LaunchOptions::parse(
                    &checkout,
                    &max_minutes,
                    &subscription_model,
                    &choice.route,
                )
                .and_then(|options| {
                    linked.review.start_with_options(
                        choice,
                        form.binding.thread(),
                        task.as_ref(),
                        self.supports_worker_hardware(),
                        &options,
                    )
                })
            }
            _ => return,
        };
        let result = request.and_then(|request| {
            let store = self
                .store()
                .ok_or("Reconnect to the host before starting a worker.")?;
            store
                .start_replica_worker(request)
                .map_err(|error| error.to_string())
        });
        if let Some(form) = self.worker_form.as_mut() {
            match result {
                Ok(request) => {
                    form.submission = Some(Submission::Waiting {
                        request,
                        target: choice.map(|choice| choice.target.clone()),
                    });
                    form.error = None;
                    window.blur(cx);
                }
                Err(error) => form.error = Some(error),
            }
        }
        cx.notify();
    }

    pub(super) fn worker_launch_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        column()
            .flex_1()
            .min_h_0()
            .child(self.worker_launch_body(cx))
            .children(self.worker_launch_footer(cx))
    }

    fn worker_launch_body(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let p = Palette::get(cx);
        let view = scroll("worker-launch");
        let Some(form) = self
            .worker_form
            .as_ref()
            .filter(|form| self.worker_binding().as_ref() == Some(&form.binding))
        else {
            return view.child(arcade::banner(
                p,
                Tone::Warning,
                "CONVERSATION CHANGED",
                "This conversation changed. Go back and open Start worker again.",
                cx,
            ));
        };
        if let Some(submission) = &form.submission {
            let linked = form.linked.is_some();
            let (tone, title, message) = match submission {
                Submission::Waiting { .. } => (
                    Tone::Accent,
                    "STARTING WORKER",
                    "Waiting for the host to confirm the worker.",
                ),
                Submission::Complete => (
                    Tone::Success,
                    "WORKER STARTED",
                    "The worker reports back to this conversation.",
                ),
                Submission::NeedsApproval => (
                    Tone::Warning,
                    "NEEDS YOU",
                    "The worker waits for your answer before it starts.",
                ),
                Submission::PreparingLinked => (
                    Tone::Accent,
                    "PREPARING CHECKOUT",
                    "The source host is preparing the checkout. Follow this worker in the conversation’s Workers list.",
                ),
                Submission::Unknown if linked => (
                    Tone::Warning,
                    "UNCONFIRMED",
                    "The source host did not confirm the request. Check Workers before starting another worker.",
                ),
                Submission::Unknown => (
                    Tone::Warning,
                    "UNCONFIRMED",
                    "The host did not confirm the request. Check Activity before starting another worker.",
                ),
            };
            return view
                .child(arcade::banner(p, tone, title, message, cx))
                .when(submission.lists_worker(linked), |view| {
                    view.child(
                        arcade::primary_keycap(button("check-worker-roster", "View Workers"), p)
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.open_placement_workers(window, cx)
                            })),
                    )
                })
                .when(matches!(submission, Submission::NeedsApproval), |view| {
                    view.child(
                        arcade::primary_keycap(
                            button("review-worker-request", "Review request"),
                            p,
                        )
                        .on_click(cx.listener(|app, _, window, cx| {
                            app.navigate(Screen::Conversation, window, cx)
                        })),
                    )
                })
                .when(matches!(submission, Submission::Complete), |view| {
                    view.child(
                        button("worker-back-to-conversation", "Back to conversation").on_click(
                            cx.listener(|app, _, window, cx| {
                                app.navigate(Screen::Conversation, window, cx)
                            }),
                        ),
                    )
                })
                .when(matches!(submission, Submission::Unknown), |view| {
                    view.child(
                        button("new-worker-form", "Start a separate worker").on_click(cx.listener(
                            |app, _, window, cx| {
                                if app.screen == Screen::WorkerLaunch
                                    && app.worker_form.as_ref().is_some_and(|form| {
                                        matches!(form.submission, Some(Submission::Unknown))
                                    })
                                {
                                    app.worker_form = None;
                                    app.navigate(Screen::Conversation, window, cx);
                                }
                            },
                        )),
                    )
                });
        }
        if let Some(linked) = &form.linked {
            return view.child(self.linked_placement_screen(form, linked, cx));
        }
        let Some(route) = &form.local_route else {
            return view.child(arcade::banner(
                p,
                Tone::Warning,
                "NO ROUTE",
                "No worker route is available on this host.",
                cx,
            ));
        };
        let offered: Vec<Route> = worker_launch::routes(&self.directory.routes)
            .cloned()
            .collect();
        let on_pick: RouteCallback = Rc::new(|app, picked, _, cx| {
            if let Some(form) = app.editable_worker_form() {
                if let ModeRequest::Level(level) = form.permission {
                    let supported = level.for_runtime(picked.runtime);
                    if supported != level {
                        form.permission = ModeRequest::Level(supported);
                    }
                }
                form.local_route = Some(picked);
                form.mode = WorkerMode::Session;
                cx.notify();
            }
        });
        let routes = self.route_selector(
            "worker-local",
            &offered,
            Some(route),
            std::slice::from_ref(route),
            ActionMode::SelectSingle,
            false,
            "No worker route is available on this host.",
            on_pick,
            cx,
        );
        let mut permissions = vec![ModeRequest::Inherit];
        for level in Level::ALL {
            if level == level.for_runtime(route.runtime) {
                permissions.push(ModeRequest::Level(level));
            }
        }
        let parent_is_yolo = self.store().is_some_and(|store| {
            store.applied_ceiling(Some(form.binding.thread())) == Some(Level::Yolo)
                || store
                    .displayed_access(Some(form.binding.thread()))
                    .is_some_and(ox_desk_core::runtime::Access::bypasses_permissions)
        });
        let starts_in_yolo = form.permission == ModeRequest::Level(Level::Yolo)
            || (form.permission == ModeRequest::Inherit && parent_is_yolo);
        view.child(
            arcade::card(p)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(arcade::eyebrow(p, Tone::Accent, "LOCAL WORKER", cx))
                        .child(arcade::status_pill(p, Tone::Muted, "THIS HOST", cx)),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(p.muted))
                        .child("The worker starts on this host in this project."),
                )
                .when(self.supports_linked_placement(), |card| {
                    card.child(
                        button("choose-linked-worker-host", "Choose host or rule").on_click(
                            cx.listener(|app, _, window, cx| app.load_linked_placement(window, cx)),
                        ),
                    )
                }),
        )
        .child(arcade::section_rule(p, "TASK", cx))
        .child(arcade::card(p).child(keyboard_on_tap(
            Textarea::new(&form.task),
            form.task.read(cx).focus_handle(cx),
        )))
        .child(routes)
        .child(arcade::section_rule(p, "RUN AS", cx))
        .child(
            arcade::card(p).child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(
                        modes(route.runtime)
                            .enumerate()
                            .map(|(index, (mode, label))| {
                                button(("worker-run-mode", index), label)
                                    .selected(form.mode == mode)
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        if let Some(form) = app.editable_worker_form() {
                                            form.mode = mode;
                                            cx.notify();
                                        }
                                    }))
                            }),
                    ),
            ),
        )
        .child(arcade::section_rule(p, "PERMISSIONS", cx))
        .child(
            arcade::card(p)
                .children(
                    permissions
                        .into_iter()
                        .enumerate()
                        .map(|(index, permission)| {
                            let label = match permission {
                                ModeRequest::Inherit => "Inherit from conversation",
                                ModeRequest::Level(level) => level.label(route.runtime),
                            };
                            button(("worker-permission", index), label)
                                .w_full()
                                .selected(form.permission == permission)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    if let Some(form) = app.editable_worker_form() {
                                        arcade::haptics::trigger(
                                            if permission == ModeRequest::Level(Level::Yolo) {
                                                arcade::haptics::Haptic::Warning
                                            } else {
                                                arcade::haptics::Haptic::Light
                                            },
                                        );
                                        form.permission = permission;
                                        cx.notify();
                                    }
                                }))
                        }),
                )
                .when(starts_in_yolo, |card| {
                    card.child(arcade::banner(
                        p,
                        Tone::Warning,
                        "YOLO",
                        "This worker will run without permission prompts.",
                        cx,
                    ))
                }),
        )
        .child(self.worker_options_card(form, route, cx))
    }

    /// Why the worker did not start, and Start itself, below the form so a
    /// failure shows next to the button that asked for it. A worker for another
    /// host has its own Start, beside the destination it names.
    fn worker_launch_footer(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let p = Palette::get(cx);
        let form = self.worker_form.as_ref().filter(|form| {
            form.submission.is_none() && self.worker_binding().as_ref() == Some(&form.binding)
        })?;
        let route = form.local_route.as_ref().filter(|_| form.linked.is_none());
        if form.error.is_none() && route.is_none() {
            return None;
        }
        let mut footer = column().pt_2();
        if let Some(error) = &form.error {
            footer = footer.child(arcade::error_banner_dismiss(
                p,
                ("worker-error", "Worker error"),
                error,
                (
                    "Mobile → Start worker",
                    self.scope.as_ref().map(|scope| scope.project.clone()),
                ),
                !self.busy,
                (
                    "dismiss-worker-error",
                    Box::new(
                        |app: &mut Mobile, _: &mut Window, _: &mut Context<Mobile>| {
                            if let Some(form) = app.worker_form.as_mut() {
                                form.error = None;
                            }
                        },
                    ),
                ),
                cx,
            ));
        }
        if let Some(route) = route {
            let offered =
                worker_launch::routes(&self.directory.routes).any(|candidate| candidate == route);
            footer = footer.child(
                arcade::primary_keycap(button("submit-worker", "Start worker"), p)
                    .w_full()
                    .disabled(
                        !offered
                            || self.ready_worker_parent().is_none()
                            || form.task.read(cx).value().trim().is_empty(),
                    )
                    .on_click(
                        cx.listener(|app, _, window, cx| app.submit_worker(None, window, cx)),
                    ),
            );
        }
        Some(footer)
    }

    pub(super) fn worker_options_card(
        &self,
        form: &WorkerForm,
        route: &Route,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let p = Palette::get(cx);
        let current_checkout = form.checkout.read(cx).value().trim().to_owned();
        let mut card = arcade::card(p)
            .child(arcade::eyebrow(p, Tone::Muted, "OPTIONS (OPTIONAL)", cx))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child("Checkout / worktree"),
            );
        if form.linked.is_none() && !form.worktrees.is_empty() {
            let mut chips = div().flex().flex_wrap().gap_2().child(
                button("worker-checkout-default", "Current folder")
                    .selected(current_checkout.is_empty())
                    .toggled(current_checkout.is_empty())
                    .on_click(cx.listener(|app, _, window, cx| {
                        if let Some(form) = app.editable_worker_form() {
                            form.checkout
                                .update(cx, |input, cx| input.set_value("", window, cx));
                            cx.notify();
                        }
                    })),
            );
            for (index, worktree) in form.worktrees.iter().enumerate() {
                let path_str = worktree.path.display().to_string();
                let name = worktree
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path_str.clone());
                let label = match &worktree.branch {
                    Some(branch) => format!("{name} · {branch}"),
                    None => name,
                };
                let selected = current_checkout == path_str;
                let value = path_str;
                chips = chips.child(
                    button(("worker-checkout-worktree", index), label)
                        .selected(selected)
                        .toggled(selected)
                        .on_click(cx.listener(move |app, _, window, cx| {
                            if let Some(form) = app.editable_worker_form() {
                                form.checkout.update(cx, |input, cx| {
                                    input.set_value(value.clone(), window, cx)
                                });
                                cx.notify();
                            }
                        })),
                );
            }
            card = card.child(chips);
        }
        card = card
            .child(keyboard_on_tap(
                Input::new(&form.checkout).min_h(px(arcade::TOUCH_TARGET)),
                form.checkout.read(cx).focus_handle(cx),
            ))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child("Time limit (minutes, 1 to 10080)"),
            )
            .child(keyboard_on_tap(
                Input::new(&form.max_minutes).min_h(px(arcade::TOUCH_TARGET)),
                form.max_minutes.read(cx).focus_handle(cx),
            ));
        if worker_launch::supports_subscription_model(route) {
            card = card
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child("Subscription model (optional)"),
                )
                .child(keyboard_on_tap(
                    Input::new(&form.subscription_model).min_h(px(arcade::TOUCH_TARGET)),
                    form.subscription_model.read(cx).focus_handle(cx),
                ));
        }
        column()
            .child(arcade::section_rule(p, "OPTIONS", cx))
            .child(card)
    }
}

fn modes(runtime: Runtime) -> impl Iterator<Item = (WorkerMode, &'static str)> {
    [
        (WorkerMode::Session, "Session"),
        (WorkerMode::Goal, "Goal"),
        (WorkerMode::Workflow, "Workflow"),
    ]
    .into_iter()
    .filter(move |(mode, _)| match mode {
        WorkerMode::Session => true,
        WorkerMode::Goal => matches!(runtime, Runtime::Codex | Runtime::Antigravity),
        WorkerMode::Workflow => runtime == Runtime::Claude,
    })
}
