use super::{Incoming, Inventory, MemoryEdit};
use crate::mobile::{button, column, scroll};
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Render, Styled as _, Task, Window,
    div, prelude::FluentBuilder as _,
};
use gpui_component::{ActiveTheme as _, Disableable as _, button::ButtonVariants as _};
use ox_desk_core::modes::Level;
use ox_host_web::client::{self, PairedClient};
use serde_json::json;
use std::io::ErrorKind;

pub(crate) struct WorkerLinks {
    client: PairedClient,
    inventory: Option<Inventory>,
    review: Option<MemoryEdit>,
    busy: bool,
    error: Option<&'static str>,
    notice: Option<&'static str>,
    _request: Option<Task<()>>,
}

impl WorkerLinks {
    pub(crate) fn new(client: PairedClient, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            client,
            inventory: None,
            review: None,
            busy: false,
            error: None,
            notice: None,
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
        self.notice = None;
        self.inventory = None;
        self.review = None;
        let client = self.client.clone();
        let task = cx.background_spawn(async move {
            let runtime = client::runtime().map_err(|_| LOAD_FAILED)?;
            runtime.block_on(read_inventory(&client))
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

    fn review(&mut self, edit: &MemoryEdit, cx: &mut Context<Self>) {
        if self.busy || self.review.is_some() || !self.has_reviewed_grant(edit) {
            return;
        }
        self.error = None;
        self.notice = None;
        self.review = Some(edit.clone());
        cx.notify();
    }

    fn has_reviewed_grant(&self, edit: &MemoryEdit) -> bool {
        self.inventory
            .as_ref()
            .is_some_and(|inventory| inventory.matches(edit))
    }

    fn save_memory(&mut self, edit: &MemoryEdit, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.review.as_ref() != Some(edit) || !self.has_reviewed_grant(edit) {
            return;
        }
        self.busy = true;
        let client = self.client.clone();
        let request = edit.request();
        let reviewed = edit.clone();
        let task = cx.background_spawn(async move {
            let Ok(runtime) = client::runtime() else {
                return (false, Err(LOAD_FAILED));
            };
            runtime.block_on(async {
                let applied = client
                    .settings(request)
                    .await
                    .is_ok_and(|reply| reply["status"] == "applied");
                // Reconcile every result, including a conflict or lost reply.
                // Only a deliberate new review may send another mutation.
                (applied, read_inventory(&client).await)
            })
        });
        self._request = Some(cx.spawn_in(window, async move |view, cx| {
            let (applied, result) = task.await;
            let _ = view.update_in(cx, |view, _, cx| {
                view.busy = false;
                if view.review.as_ref() != Some(&reviewed) || !view.has_reviewed_grant(&reviewed) {
                    cx.notify();
                    return;
                }
                view.review = None;
                view.inventory = None;
                match result {
                    Ok(inventory) => {
                        if applied && reviewed.verified(&inventory) {
                            view.notice = Some(if reviewed.enabled() {
                                "Memory sync is allowed for this link."
                            } else {
                                "Memory sync is disabled for this link."
                            });
                        } else {
                            view.error = Some(
                                "The change could not be confirmed. Review the refreshed access before trying again.",
                            );
                        }
                        view.inventory = Some(inventory);
                    }
                    Err(_) => {
                        view.error = Some(
                            "Could not verify the saved access. Refresh links before trying again.",
                        );
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

const LOAD_FAILED: &str = "Could not load worker links. Refresh to try again.";

async fn read_inventory(client: &PairedClient) -> Result<Inventory, &'static str> {
    let reply = client
        .settings(json!({"action": "worker_links"}))
        .await
        .map_err(|error| match error.kind() {
            ErrorKind::InvalidInput | ErrorKind::Unsupported => {
                "Update the host to view its worker links."
            }
            ErrorKind::PermissionDenied => "The host refused access to worker links.",
            _ => LOAD_FAILED,
        })?;
    serde_json::from_value(reply)
        .map_err(|_| "The host returned an unsupported worker links response.")
}

fn title(text: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(text.into())
}

fn incoming(
    link: &Incoming,
    index: usize,
    inventory: &Inventory,
    view: &WorkerLinks,
    cx: &mut Context<WorkerLinks>,
) -> gpui::Div {
    let grant = &link.worker;
    let mode = match grant.ceiling {
        Level::Read => "Read",
        Level::Write => "Write",
        Level::Classifier => "Auto-review",
        Level::Yolo => "YOLO",
    };
    let state = |allowed| if allowed { "allowed" } else { "disabled" };
    let card = column()
        .p_2()
        .rounded_md()
        .bg(cx.theme().secondary)
        .child(title(link.label.clone()))
        .child(format!("Worker launches {}", state(grant.may_launch)))
        .child(format!("Maximum worker mode · {mode}"))
        .child(format!("Memory sync {}", state(grant.may_sync_memory)))
        .when(inventory.supports_session_moves, |card| {
            card.child(format!("Session moves {}", state(grant.may_accept_moves)))
        });
    let Some(edit) = link.memory_edit().filter(|edit| inventory.matches(edit)) else {
        return card;
    };
    if view.review.as_ref() != Some(&edit) {
        let action = if edit.enabled() {
            "Review allowing memory sync"
        } else {
            "Review disabling memory sync"
        };
        return card.child(
            button(("review-memory-sync", index), action)
                .accessibility_label(format!("{action} for {}", link.label))
                .disabled(view.busy || view.review.is_some())
                .on_click(cx.listener(move |view, _, _, cx| view.review(&edit, cx))),
        );
    }
    let (confirm, detail) = if edit.enabled() {
        (
            "Allow memory sync",
            "This linked host can exchange public and private OX Memory entries with this host. Local-only entries stay on their own host.",
        )
    } else {
        (
            "Disable memory sync",
            "This link will stop authorizing new memory sync requests. Copies already exchanged stay on their hosts.",
        )
    };
    let cancel = edit.clone();
    card.child(div().text_sm().child(detail))
        .child(
            button(
                ("confirm-memory-sync", index),
                if view.busy { "Saving…" } else { confirm },
            )
            .primary()
            .disabled(view.busy)
            .on_click(cx.listener(move |view, _, window, cx| {
                view.save_memory(&edit, window, cx);
            })),
        )
        .child(
            button(("cancel-memory-sync", index), "Cancel")
                .disabled(view.busy)
                .on_click(cx.listener(move |view, _, _, cx| {
                    if !view.busy && view.review.as_ref() == Some(&cancel) {
                        view.review = None;
                        cx.notify();
                    }
                })),
        )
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
            .when_some(self.notice, |view, notice| {
                view.child(div().text_sm().text_color(cx.theme().success).child(notice))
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
                            .enumerate()
                            .map(|(index, link)| incoming(link, index, inventory, self, cx)),
                    )
            })
    }
}
