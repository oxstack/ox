use super::{Incoming, Inventory};
use crate::mobile::{button, column, scroll};
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Render, Styled as _, Task, Window,
    div, prelude::FluentBuilder as _,
};
use gpui_component::{ActiveTheme as _, Disableable as _};
use ox_desk_core::modes::Level;
use ox_host_web::client::{self, PairedClient};
use serde_json::json;
use std::io::ErrorKind;

pub(crate) struct WorkerLinks {
    client: PairedClient,
    inventory: Option<Inventory>,
    busy: bool,
    error: Option<&'static str>,
    _request: Option<Task<()>>,
}

impl WorkerLinks {
    pub(crate) fn new(client: PairedClient, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            client,
            inventory: None,
            busy: false,
            error: None,
            _request: None,
        };
        view.refresh(window, cx);
        view
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        self.inventory = None;
        let client = self.client.clone();
        let task = cx.background_spawn(async move {
            let failed = "Could not load worker links. Refresh to try again.";
            let runtime = client::runtime().map_err(|_| failed)?;
            let reply = runtime
                .block_on(client.settings(json!({"action": "worker_links"})))
                .map_err(|error| match error.kind() {
                    ErrorKind::InvalidInput | ErrorKind::Unsupported => {
                        "Update the host to view its worker links."
                    }
                    ErrorKind::PermissionDenied => "The host refused access to worker links.",
                    _ => failed,
                })?;
            serde_json::from_value::<Inventory>(reply)
                .map_err(|_| "The host returned an unsupported worker links response.")
        });
        self._request = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, _, cx| {
                view.busy = false;
                match result {
                    Ok(inventory) => view.inventory = Some(inventory),
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

fn title(text: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(text.into())
}

fn incoming(link: &Incoming, show_moves: bool, cx: &Context<WorkerLinks>) -> gpui::Div {
    let grant = &link.worker;
    let mode = match grant.ceiling {
        Level::Read => "Read",
        Level::Write => "Write",
        Level::Classifier => "Auto-review",
        Level::Yolo => "YOLO",
    };
    let state = |allowed| if allowed { "allowed" } else { "disabled" };
    column()
        .p_2()
        .rounded_md()
        .bg(cx.theme().secondary)
        .child(title(link.label.clone()))
        .child(format!("Worker launches {}", state(grant.may_launch)))
        .child(format!("Maximum worker mode · {mode}"))
        .child(format!("Memory sync {}", state(grant.may_sync_memory)))
        .when(show_moves, |card| {
            card.child(format!("Session moves {}", state(grant.may_accept_moves)))
        })
}

impl Render for WorkerLinks {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        scroll("worker-links")
            .child(
                button(
                    "refresh-worker-links",
                    if self.busy {
                        "Loading…"
                    } else {
                        "Refresh links"
                    },
                )
                .disabled(self.busy)
                .on_click(cx.listener(|view, _, window, cx| view.refresh(window, cx))),
            )
            .when_some(self.error, |view, error| {
                view.child(div().text_sm().text_color(cx.theme().danger).child(error))
            })
            .when_some(self.inventory.as_ref(), |view, inventory| {
                view.child(title("Outgoing links"))
                    .when(inventory.outgoing.is_empty(), |view| {
                        view.child("No outgoing worker links.")
                    })
                    .children(inventory.outgoing.iter().map(|link| {
                        column()
                            .p_2()
                            .rounded_md()
                            .bg(cx.theme().secondary)
                            .child(title(link.name.clone()))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(link.origin.clone()),
                            )
                    }))
                    .child(title("Incoming links"))
                    .when(inventory.incoming.is_empty(), |view| {
                        view.child("No incoming worker links.")
                    })
                    .children(
                        inventory
                            .incoming
                            .iter()
                            .map(|link| incoming(link, inventory.supports_session_moves, cx)),
                    )
            })
    }
}
