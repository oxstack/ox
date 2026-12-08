use super::{Mobile, Screen, button, column};
use crate::{
    arcade::{self, Palette, Tone},
    move_destinations, move_status,
    session_usage::Binding,
};
use gpui::{Context, IntoElement, ParentElement as _, Styled as _, div};
use gpui_component::{Disableable as _, button::ButtonVariants as _};
use ox_desk_core::{links::LinkEvent, store::Connection};

#[derive(Clone, PartialEq, Eq)]
struct Target {
    binding: Binding,
    operation: String,
}

struct Pending {
    request: String,
    control: move_status::Control,
}

pub(super) struct MoveControlState {
    target: Target,
    pending: Option<Pending>,
    feedback: Option<String>,
}

impl Mobile {
    fn move_controls_info(&self) -> Option<(Target, &'static [move_status::Control])> {
        let client = self.client.as_ref()?;
        let store = self.store()?;
        let owner = self.owner()?;
        let controls = move_status::controls(
            store.state() == &Connection::Ready,
            store.session_mark(owner, "move"),
        )?;
        Some((
            Target {
                binding: Binding::new(
                    client.local_pairing_id().to_owned(),
                    self.scope.clone()?,
                    owner.to_owned(),
                ),
                operation: controls.operation.to_owned(),
            },
            controls.actions,
        ))
    }

    fn request_move_control(
        &mut self,
        target: &Target,
        control: move_status::Control,
        cx: &mut Context<Self>,
    ) {
        if self.screen != Screen::Conversation
            || self
                .move_control
                .as_ref()
                .is_some_and(|state| state.pending.is_some())
            || self
                .move_controls_info()
                .is_none_or(|(fresh, actions)| &fresh != target || !actions.contains(&control))
        {
            return;
        }
        let Some(store) = self.store() else { return };
        let operation = target.operation.clone();
        let request = match control {
            move_status::Control::Cancel => store.cancel_replica_move(operation),
            move_status::Control::Check => store.check_replica_move(operation),
            move_status::Control::Retry => store.retry_replica_move(operation),
        };
        let (pending, feedback) = match request {
            Ok(request) => (Some(Pending { request, control }), None),
            Err(error) => (None, Some(error.to_string())),
        };
        self.move_control = Some(MoveControlState {
            target: target.clone(),
            pending,
            feedback,
        });
        cx.notify();
    }

    /// Consume a reply only on the same connection and for the exact request,
    /// even if the operator is now looking at another conversation.
    pub(super) fn apply_move_control_reply(&mut self, events: &[LinkEvent]) {
        let Some(state) = self.move_control.as_mut() else {
            return;
        };
        let Some(pending) = state.pending.as_ref() else {
            return;
        };
        let feedback = events.iter().find_map(|event| match event {
            LinkEvent::Closed { .. } => Some(
                "The host did not confirm this request. Check the move status when it reconnects."
                    .to_owned(),
            ),
            other => move_destinations::reply(&pending.request, other).map(|reply| match reply {
                move_destinations::Reply::Accepted => match pending.control {
                    move_status::Control::Cancel => {
                        "The host accepted the cancellation request.".into()
                    }
                    move_status::Control::Check => "The host checked the move.".into(),
                    move_status::Control::Retry => "The host accepted the retry request.".into(),
                },
                move_destinations::Reply::Refused(reason) => reason,
            }),
        });
        if let Some(feedback) = feedback {
            state.feedback = Some(feedback);
            state.pending = None;
        }
    }

    pub(super) fn move_control_connection_replaced(&mut self) {
        if let Some(state) = self.move_control.as_mut()
            && state.pending.take().is_some()
        {
            state.feedback = Some("The connection changed before the host confirmed this request. Check the latest move status.".into());
        }
    }

    pub(super) fn move_control_buttons(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let (target, actions) = self.move_controls_info()?;
        let p = Palette::get(cx);
        let pending = self
            .move_control
            .as_ref()
            .is_some_and(|state| state.pending.is_some());
        let mut view = column()
            .child(arcade::section_rule(p, "MOVE CONTROLS", cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(actions.iter().enumerate().map(|(index, control)| {
                        let target = target.clone();
                        let control = *control;
                        let title = match control {
                            move_status::Control::Cancel => "Cancel move",
                            move_status::Control::Check => "Check move status",
                            move_status::Control::Retry => "Try move again",
                        };
                        let control_button = match control {
                            move_status::Control::Cancel => {
                                button(("move-control", index), title).danger()
                            }
                            move_status::Control::Retry => {
                                arcade::primary_keycap(button(("move-control", index), title), p)
                            }
                            move_status::Control::Check => button(("move-control", index), title),
                        };
                        control_button.disabled(pending).on_click(cx.listener(
                            move |app, _, _, cx| {
                                app.request_move_control(&target, control, cx);
                            },
                        ))
                    })),
            );
        if let Some(state) = self
            .move_control
            .as_ref()
            .filter(|state| state.target == target)
        {
            if state.pending.is_some() {
                view = view.child(arcade::banner(
                    p,
                    Tone::Accent,
                    "WAITING",
                    "Waiting for the host to confirm…",
                    cx,
                ));
            } else if let Some(message) = state.feedback.as_deref() {
                view = view.child(arcade::banner_dismiss(
                    p,
                    Tone::Muted,
                    "MOVE STATUS",
                    message.to_owned(),
                    "dismiss-move-status",
                    cx.listener(|app, _, _, cx| {
                        if let Some(state) = app.move_control.as_mut() {
                            state.feedback = None;
                        }
                        cx.notify();
                    }),
                    cx,
                ));
            }
        }
        Some(view)
    }
}
