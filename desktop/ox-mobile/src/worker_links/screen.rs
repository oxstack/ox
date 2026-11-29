use super::{Incoming, Inventory, MemoryEdit};
use crate::{
    arcade::{self, Palette, Tone},
    mobile::{button, scroll},
};
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Render, Styled as _, Task, Window,
    div, prelude::FluentBuilder as _, rgb,
};
use gpui_component::{ActiveTheme as _, Disableable as _};
use ox_desk_core::modes::Level;
use ox_host_web::client::{self, PairedClient};
use serde_json::json;
use std::io::ErrorKind;

pub(crate) struct WorkerLinks {
    client: PairedClient,
    inventory: Option<Inventory>,
    pending: Option<MemoryEdit>,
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
            pending: None,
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

    fn has_grant(&self, edit: &MemoryEdit) -> bool {
        self.inventory
            .as_ref()
            .is_some_and(|inventory| inventory.matches(edit))
    }

    fn save_memory(&mut self, edit: &MemoryEdit, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || !self.has_grant(edit) {
            return;
        }
        self.busy = true;
        self.error = None;
        self.notice = None;
        self.pending = Some(edit.clone());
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
                // Only a new user action may send another mutation.
                (applied, read_inventory(&client).await)
            })
        });
        self._request = Some(cx.spawn_in(window, async move |view, cx| {
            let (applied, result) = task.await;
            let _ = view.update_in(cx, |view, _, cx| {
                view.busy = false;
                if view.pending.take().as_ref() != Some(&reviewed) || !view.has_grant(&reviewed) {
                    cx.notify();
                    return;
                }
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
    let palette = Palette::get(cx);
    let grant = &link.worker;
    let (mode, mode_tone) = match grant.ceiling {
        Level::Read => ("READ", Tone::Accent),
        Level::Write => ("WRITE", Tone::Accent),
        Level::Classifier => ("AUTO-REVIEW", Tone::Success),
        Level::Yolo => ("YOLO", Tone::Warning),
    };
    let state = |allowed| if allowed { "allowed" } else { "disabled" };
    let card = arcade::card(palette)
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(title(link.label.clone()))
                .child(arcade::status_pill(palette, mode_tone, mode, cx)),
        )
        .child(
            div()
                .text_sm()
                .text_color(rgb(palette.muted))
                .child(format!("Worker launches {}", state(grant.may_launch))),
        )
        .child(
            div()
                .text_sm()
                .text_color(rgb(palette.muted))
                .child(format!("Memory sync {}", state(grant.may_sync_memory))),
        )
        .when(inventory.supports_session_moves, |card| {
            card.child(
                div()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .child(format!("Session moves {}", state(grant.may_accept_moves))),
            )
        });
    let Some(edit) = link.memory_edit().filter(|edit| inventory.matches(edit)) else {
        return card;
    };
    let (action, detail) = if edit.enabled() {
        (
            "Allow memory sync",
            "Allow this linked host to exchange public and private OX Memory entries. Local-only entries stay on their own host.",
        )
    } else {
        (
            "Disable memory sync",
            "This link will stop authorizing new memory sync requests. Copies already exchanged stay on their hosts.",
        )
    };
    let pending = view.pending.as_ref() == Some(&edit);
    card.child(div().text_sm().child(detail)).child(
        arcade::primary_keycap(
            button(
                ("save-memory-sync", index),
                if pending { "Saving…" } else { action },
            ),
            palette,
        )
        .accessibility_label(format!("{action} for {}", link.label))
        .disabled(view.busy)
        .on_click(cx.listener(move |view, _, window, cx| {
            view.save_memory(&edit, window, cx);
        })),
    )
}

impl Render for WorkerLinks {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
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
                view.child(arcade::banner(palette, Tone::Error, "ERROR", error, cx))
            })
            .when_some(self.notice, |view, notice| {
                view.child(arcade::banner(palette, Tone::Success, "SAVED", notice, cx))
            })
            .when_some(self.inventory.as_ref(), |view, inventory| {
                view.child(arcade::section_rule(palette, "OUTGOING LINKS", cx))
                    .when(inventory.outgoing.is_empty(), |view| {
                        view.child(
                            arcade::card(palette).child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(palette.muted))
                                    .child("No outgoing worker links."),
                            ),
                        )
                    })
                    .children(inventory.outgoing.iter().map(|link| {
                        arcade::card(palette).child(title(link.name.clone())).child(
                            div()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .truncate()
                                .text_color(rgb(palette.muted))
                                .child(link.origin.clone()),
                        )
                    }))
                    .child(arcade::section_rule(palette, "INCOMING LINKS", cx))
                    .when(inventory.incoming.is_empty(), |view| {
                        view.child(
                            arcade::card(palette).child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(palette.muted))
                                    .child("No incoming worker links."),
                            ),
                        )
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
