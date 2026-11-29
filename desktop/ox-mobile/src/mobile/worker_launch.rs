use super::{Mobile, Screen, button, column, scroll};
use crate::{keyboard_on_tap, session_usage::Binding, worker_launch};
use gpui::{
    AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Styled as _,
    Subscription, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _,
    button::ButtonVariants as _,
    input::{Textarea, TextareaState},
};
use ox_desk_core::{
    links::LinkEvent,
    modes::{Level, ModeRequest},
    origin::WorkerMode,
    runtime::{Route, Runtime},
    store::Connection,
};

#[derive(Clone)]
enum Submission {
    Waiting(String),
    Complete(&'static str),
    Unknown,
}

pub(super) struct WorkerForm {
    binding: Binding,
    route: Route,
    task: Entity<TextareaState>,
    _input: Subscription,
    mode: WorkerMode,
    permission: ModeRequest,
    submission: Option<Submission>,
    error: Option<String>,
}

impl Mobile {
    fn worker_launch_binding(&self) -> Option<Binding> {
        Some(Binding::new(
            self.client.as_ref()?.local_pairing_id().to_owned(),
            self.scope.clone()?,
            self.owner()?.to_owned(),
        ))
    }

    pub(super) fn can_start_worker(&self) -> bool {
        self.owner()
            .and_then(|owner| {
                self.store()
                    .filter(|store| store.state() == &Connection::Ready)?
                    .transcript(owner)
            })
            .is_some_and(|transcript| transcript.is_ready())
            && worker_launch::routes(&self.directory.routes)
                .next()
                .is_some()
    }

    pub(super) fn open_worker_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen != Screen::Conversation || !self.can_start_worker() {
            return;
        }
        let Some(binding) = self.worker_launch_binding() else {
            return;
        };
        if self.worker_form.as_ref().is_none_or(|form| {
            form.binding != binding || matches!(form.submission, Some(Submission::Complete(_)))
        }) {
            let preferred = self.scope.as_ref().map(|scope| &scope.route);
            let Some(route) = worker_launch::routes(&self.directory.routes)
                .find(|route| Some(*route) == preferred)
                .or_else(|| worker_launch::routes(&self.directory.routes).next())
                .cloned()
            else {
                return;
            };
            let task = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(3, 8)
                    .placeholder("What should the worker do?")
            });
            let input = cx.subscribe_in(&task, window, |_, _, event, _, cx| {
                super::keyboard(event);
                cx.notify();
            });
            self.worker_form = Some(WorkerForm {
                binding,
                route,
                task,
                _input: input,
                mode: WorkerMode::Session,
                permission: ModeRequest::Inherit,
                submission: None,
                error: None,
            });
        }
        self.interrupt_tap();
        self.navigate(Screen::WorkerLaunch, window, cx);
    }

    pub(super) fn worker_reply(&self, events: &[LinkEvent]) -> Option<worker_launch::Reply> {
        let form = self.worker_form.as_ref()?;
        let Submission::Waiting(request) = form.submission.as_ref()? else {
            return None;
        };
        // This receiver belongs to the same subscription that sent the
        // request. Replacement marks pending work unknown before the new
        // receiver starts, even if another thread now owns the view.
        events
            .iter()
            .find_map(|event| worker_launch::reply(request, event))
    }

    pub(super) fn finish_worker(&mut self, reply: worker_launch::Reply) {
        let Some(form) = self.worker_form.as_mut() else {
            return;
        };
        form.submission = match reply {
            worker_launch::Reply::Accepted => Some(Submission::Complete(
                "The host accepted the worker. Find it in Live sessions.",
            )),
            worker_launch::Reply::NeedsApproval => Some(Submission::Complete(
                "The worker needs a person. Check the conversation and Live sessions for the request.",
            )),
            worker_launch::Reply::Unknown => Some(Submission::Unknown),
            worker_launch::Reply::Refused(error) => {
                form.error = Some(error);
                None
            }
        };
    }

    pub(super) fn worker_connection_replaced(&mut self) {
        if let Some(form) = self.worker_form.as_mut()
            && matches!(form.submission, Some(Submission::Waiting(_)))
        {
            form.submission = Some(Submission::Unknown);
        }
    }

    fn submit_worker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.worker_form.as_ref() else {
            return;
        };
        if self.screen != Screen::WorkerLaunch
            || form.submission.is_some()
            || self.worker_launch_binding().as_ref() != Some(&form.binding)
            || !self.can_start_worker()
        {
            return;
        }
        let request = worker_launch::start(
            form.binding.thread(),
            &form.route,
            &self.directory.routes,
            form.task.read(cx).value().as_ref(),
            form.mode,
            form.permission,
        );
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
                    form.submission = Some(Submission::Waiting(request));
                    form.error = None;
                    window.blur(cx);
                }
                Err(error) => form.error = Some(error),
            }
        }
        cx.notify();
    }

    pub(super) fn worker_launch_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut view = scroll("worker-launch");
        let Some(form) = self
            .worker_form
            .as_ref()
            .filter(|form| self.worker_launch_binding().as_ref() == Some(&form.binding))
        else {
            return view.child("This conversation changed. Go back and open Start worker again.");
        };
        if let Some(submission) = &form.submission {
            return view.child(match submission {
                Submission::Waiting(_) => "Waiting for the host to confirm the worker.",
                Submission::Complete(message) => message,
                Submission::Unknown => "The host did not confirm the request. Check Live sessions before starting another worker.",
            }).when(matches!(submission, Submission::Unknown), |view| {
                view.child(button("new-worker-form", "Start a separate worker").on_click(
                    cx.listener(|app, _, window, cx| {
                        if app.screen == Screen::WorkerLaunch && app.worker_form.as_ref().is_some_and(|form| matches!(form.submission, Some(Submission::Unknown))) {
                            app.worker_form = None;
                            app.navigate(Screen::Conversation, window, cx);
                        }
                    }),
                ))
            });
        }
        if let Some(error) = &form.error {
            view = view.child(div().text_color(cx.theme().danger).child(error.clone()));
        }
        let routes = column().child("Model route").children(
            worker_launch::routes(&self.directory.routes)
                .enumerate()
                .map(|(index, route)| {
                    let label = route.label();
                    let route = route.clone();
                    button(("worker-model-route", index), label)
                        .selected(form.route == route)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if let Some(form) = app
                                .worker_form
                                .as_mut()
                                .filter(|form| form.submission.is_none())
                            {
                                form.route = route.clone();
                                form.mode = WorkerMode::Session;
                                cx.notify();
                            }
                        }))
                }),
        );
        let modes = [
            (WorkerMode::Session, "Session"),
            (WorkerMode::Goal, "Goal"),
            (WorkerMode::Workflow, "Workflow"),
        ];
        let permissions = [
            ModeRequest::Inherit,
            ModeRequest::Level(Level::Read),
            ModeRequest::Level(Level::Write),
            ModeRequest::Level(Level::Classifier),
        ];
        view.child("The worker starts on this host in this project.")
            .child(keyboard_on_tap(
                Textarea::new(&form.task),
                form.task.read(cx).focus_handle(cx),
            ))
            .child(routes)
            .child(
                column().child("Run as").children(
                    modes
                        .into_iter()
                        .filter(|(mode, _)| match mode {
                            WorkerMode::Session => true,
                            WorkerMode::Goal => form.route.runtime == Runtime::Codex,
                            WorkerMode::Workflow => form.route.runtime == Runtime::Claude,
                        })
                        .enumerate()
                        .map(|(index, (mode, label))| {
                            button(("worker-run-mode", index), label)
                                .selected(form.mode == mode)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    if let Some(form) = app
                                        .worker_form
                                        .as_mut()
                                        .filter(|form| form.submission.is_none())
                                    {
                                        form.mode = mode;
                                        cx.notify();
                                    }
                                }))
                        }),
                ),
            )
            .child(
                column()
                    .child("Permissions")
                    .children(
                        permissions
                            .into_iter()
                            .enumerate()
                            .map(|(index, permission)| {
                                let label = match permission {
                                    ModeRequest::Inherit => "Inherit from conversation",
                                    ModeRequest::Level(level) => level.label(form.route.runtime),
                                };
                                button(("worker-permission", index), label)
                                    .selected(form.permission == permission)
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        if let Some(form) = app
                                            .worker_form
                                            .as_mut()
                                            .filter(|form| form.submission.is_none())
                                        {
                                            form.permission = permission;
                                            cx.notify();
                                        }
                                    }))
                            }),
                    ),
            )
            .child(
                button("submit-worker", "Start worker")
                    .primary()
                    .disabled(
                        !self.can_start_worker() || form.task.read(cx).value().trim().is_empty(),
                    )
                    .on_click(cx.listener(|app, _, window, cx| app.submit_worker(window, cx))),
            )
    }
}
