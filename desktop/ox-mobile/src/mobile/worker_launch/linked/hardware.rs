use super::{LinkedForm, Mobile, button, column};
use crate::worker_launch::Inventory;
use gpui::{
    Context, IntoElement, ParentElement as _, Styled as _, div, prelude::FluentBuilder as _,
};
use gpui_component::{Disableable as _, Selectable as _, button::Button};
use ox_desk_core::origin::WorkerNeeds;
use std::collections::BTreeSet;
use uuid::Uuid;

const RAM_GB: &[u32] = &[8, 16, 32, 64, 128, 256];
const CPUS: &[u32] = &[2, 4, 8, 16, 32, 64];

fn next<T: Clone + PartialEq>(choices: &[T], current: Option<&T>) -> Option<T> {
    match current {
        Some(current) => choices
            .iter()
            .position(|choice| choice == current)
            .and_then(|index| choices.get(index + 1)),
        None => choices.first(),
    }
    .cloned()
}

fn os_label(os: &str) -> &str {
    match os {
        "linux" => "Linux",
        "macos" => "macOS",
        "windows" => "Windows",
        _ => os,
    }
}

pub(super) fn summary(needs: &WorkerNeeds) -> String {
    needs
        .memory_gb
        .map(|gb| format!("{gb} GB RAM"))
        .into_iter()
        .chain(needs.cpus.map(|cpus| format!("{cpus} CPUs")))
        .chain(needs.os.as_deref().map(os_label).map(str::to_owned))
        .chain(needs.gpu.then(|| "GPU required".into()))
        .collect::<Vec<_>>()
        .join(" · ")
}

fn requirement_button(
    id: &'static str,
    label: String,
    snapshot: Uuid,
    edit: impl Fn(&mut WorkerNeeds) + 'static,
    cx: &Context<Mobile>,
) -> Button {
    button(id, label).on_click(cx.listener(move |app, _, _, cx| {
        app.edit_worker_needs(snapshot, &edit, cx);
    }))
}

impl Mobile {
    fn edit_worker_needs(
        &mut self,
        snapshot: Uuid,
        update: impl FnOnce(&mut WorkerNeeds),
        cx: &mut Context<Self>,
    ) {
        if !self.supports_worker_hardware() {
            return;
        }
        let Some(form) = self.editable_worker_form() else {
            return;
        };
        let Some(linked) = &mut form.linked else {
            return;
        };
        if !linked.hardware_open
            || !linked
                .review
                .snapshot()
                .is_some_and(|(id, _)| id == snapshot)
        {
            return;
        }
        let mut needs = linked.review.needs().cloned().unwrap_or_default();
        update(&mut needs);
        if linked.set_needs(needs) {
            form.error = None;
            cx.notify();
        }
    }

    pub(super) fn worker_hardware_controls(
        &self,
        linked: &LinkedForm,
        snapshot: Uuid,
        inventory: &Inventory,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let needs = linked.review.needs().cloned().unwrap_or_default();
        let label = if linked.hardware_open {
            "Hide hardware requirements".into()
        } else if linked.review.needs().is_some() {
            format!("Hardware requirements · {}", summary(&needs))
        } else {
            "Hardware requirements".into()
        };
        column()
            .child(
                button("linked-worker-hardware", label).on_click(cx.listener(
                    move |app, _, _, cx| {
                        if app.supports_worker_hardware()
                            && let Some(linked) = app
                                .editable_worker_form()
                                .and_then(|form| form.linked.as_mut())
                            && linked
                                .review
                                .snapshot()
                                .is_some_and(|(id, _)| id == snapshot)
                        {
                            linked.hardware_open = !linked.hardware_open;
                            cx.notify();
                        }
                    },
                )),
            )
            .when(linked.hardware_open, |view| {
                let systems: Vec<_> = inventory
                    .destinations
                    .iter()
                    .filter(|row| row.unavailable.is_none())
                    .filter_map(|row| row.resources.as_ref().map(|r| r.os.to_ascii_lowercase()))
                    .filter(|os| {
                        !os.is_empty()
                            && os.len() <= 128
                            && os
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    })
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                let os_unavailable = systems.is_empty() && needs.os.is_none();
                view.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            requirement_button(
                                "linked-worker-min-ram",
                                needs.memory_gb.map_or_else(
                                    || "RAM: Any".into(),
                                    |gb| format!("RAM: {gb} GB min"),
                                ),
                                snapshot,
                                |needs| needs.memory_gb = next(RAM_GB, needs.memory_gb.as_ref()),
                                cx,
                            )
                            .selected(needs.memory_gb.is_some()),
                        )
                        .child(
                            requirement_button(
                                "linked-worker-min-cpus",
                                needs.cpus.map_or_else(
                                    || "CPUs: Any".into(),
                                    |count| format!("CPUs: {count} min"),
                                ),
                                snapshot,
                                |needs| needs.cpus = next(CPUS, needs.cpus.as_ref()),
                                cx,
                            )
                            .selected(needs.cpus.is_some()),
                        )
                        .child(
                            requirement_button(
                                "linked-worker-os",
                                format!("OS: {}", needs.os.as_deref().map_or("Any", os_label)),
                                snapshot,
                                move |needs| needs.os = next(&systems, needs.os.as_ref()),
                                cx,
                            )
                            .selected(needs.os.is_some())
                            .disabled(os_unavailable),
                        )
                        .child(
                            requirement_button(
                                "linked-worker-gpu",
                                "Require GPU".into(),
                                snapshot,
                                |needs| needs.gpu = !needs.gpu,
                                cx,
                            )
                            .selected(needs.gpu),
                        )
                        .when(linked.review.needs().is_some(), |view| {
                            view.child(requirement_button(
                                "linked-worker-clear-hardware",
                                "Clear requirements".into(),
                                snapshot,
                                |needs| *needs = WorkerNeeds::default(),
                                cx,
                            ))
                        }),
                )
            })
    }
}
