use super::{GrantEdit, GrantKind, Incoming, Inventory, Link, LinkEdit};
use crate::{
    arcade::{self, Palette, Tone},
    mobile::{Mobile, button, scroll},
};
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Render, Styled as _, Task, Window,
    div, prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{ActiveTheme as _, Disableable as _, button::ButtonVariants as _};
use ox_desk_core::modes::Level;
use ox_host_web::client::{self, PairedClient};
use serde_json::json;
use std::io::ErrorKind;

pub(crate) struct WorkerLinks {
    client: PairedClient,
    inventory: Option<Inventory>,
    pending: Option<GrantEdit>,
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

    fn has_grant(&self, edit: &GrantEdit) -> bool {
        self.inventory
            .as_ref()
            .is_some_and(|inventory| inventory.matches(edit))
    }

    fn add_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        match Mobile::read_clipboard(cx)
            .ok_or("Copy a worker invitation from the receiving host first.")
            .and_then(LinkEdit::from_clipboard)
        {
            Ok(edit) => self.change_link(edit, window, cx),
            Err(error) => {
                self.notice = None;
                self.error = Some(error);
                cx.notify();
            }
        }
    }

    fn remove_link(&mut self, link: Link, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .inventory
            .as_ref()
            .is_some_and(|inventory| inventory.contains(&link))
        {
            self.change_link(LinkEdit::Remove(link), window, cx);
        }
    }

    fn change_link(&mut self, edit: LinkEdit, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        self.notice = None;
        let client = self.client.clone();
        let task = cx.background_spawn(async move {
            let runtime = client::runtime().map_err(|_| LOAD_FAILED)?;
            runtime.block_on(async {
                let reply = client.settings(edit.request()).await;
                let inventory = read_inventory(&client).await?;
                let result = match reply {
                    Ok(reply) => edit.verified(&reply, &inventory),
                    Err(_) => {
                        Err("The change could not be confirmed. Review the refreshed links before trying again.")
                    }
                };
                Ok((inventory, result))
            })
        });
        self._request = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, _, cx| {
                view.busy = false;
                view.inventory = None;
                match result {
                    Ok((inventory, result)) => {
                        view.inventory = Some(inventory);
                        match result {
                            Ok(notice) => view.notice = Some(notice),
                            Err(error) => view.error = Some(error),
                        }
                    }
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn save_grant(&mut self, edit: &GrantEdit, window: &mut Window, cx: &mut Context<Self>) {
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
                            view.notice = Some(match (reviewed.kind, reviewed.enabled()) {
                                (GrantKind::Memory, true) => "Memory sync is allowed for this link.",
                                (GrantKind::Memory, false) => "Memory sync is disabled for this link.",
                                (GrantKind::Routines, true) => "Routine access is allowed for this link.",
                                (GrantKind::Routines, false) => "Routine access is disabled for this link.",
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

fn title(text: impl Into<gpui::SharedString>, palette: Palette) -> gpui::Div {
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(rgb(palette.fg))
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
    let mut card = arcade::card(palette)
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(title(link.label.clone(), palette))
                .child(arcade::status_pill(palette, mode_tone, mode, cx)),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .child(arcade::status_pill(
                    palette,
                    if grant.may_launch {
                        Tone::Success
                    } else {
                        Tone::Muted
                    },
                    if grant.may_launch {
                        "WORKERS ON"
                    } else {
                        "WORKERS OFF"
                    },
                    cx,
                ))
                .child(arcade::status_pill(
                    palette,
                    if grant.may_sync_memory {
                        Tone::Success
                    } else {
                        Tone::Muted
                    },
                    if grant.may_sync_memory {
                        "MEMORY ON"
                    } else {
                        "MEMORY OFF"
                    },
                    cx,
                ))
                .when(inventory.supports_session_moves, |row| {
                    row.child(arcade::status_pill(
                        palette,
                        if grant.may_accept_moves {
                            Tone::Success
                        } else {
                            Tone::Muted
                        },
                        if grant.may_accept_moves {
                            "MOVES ON"
                        } else {
                            "MOVES OFF"
                        },
                        cx,
                    ))
                }),
        );
    card = if grant.may_launch
        && grant.ceiling == Level::Yolo
        && let Some(policy) = inventory.mode_policy
    {
        card.child(
            div()
                .text_xs()
                .text_color(rgb(palette.muted))
                .child(format!(
                    "{} · {}",
                    policy.label(),
                    policy.linked_yolo_description()
                )),
        )
    } else {
        card
    };
    for kind in [GrantKind::Memory, GrantKind::Routines] {
        if kind == GrantKind::Routines && !inventory.supports_routine_access {
            continue;
        }
        let Some(edit) = link.grant_edit(kind).filter(|edit| inventory.matches(edit)) else {
            continue;
        };
        let enabling = edit.enabled();
        let (id, action, detail) = match (kind, enabling) {
            (GrantKind::Memory, true) => (
                "save-memory-sync",
                "Allow memory sync",
                "Allow this linked host to exchange public and private OX Memory entries. Local-only entries stay on their own host.",
            ),
            (GrantKind::Memory, false) => (
                "save-memory-sync",
                "Disable memory sync",
                "This link will stop authorizing new memory sync requests. Copies already exchanged stay on their hosts.",
            ),
            (GrantKind::Routines, true) => (
                "save-routine-access",
                "Allow routine access",
                "Let this linked host read and manage routines here within its access ceiling.",
            ),
            (GrantKind::Routines, false) => (
                "save-routine-access",
                "Disable routine access",
                "This link will stop authorizing new routine requests.",
            ),
        };
        let pending = view.pending.as_ref() == Some(&edit);
        card = card
            .child(div().text_xs().text_color(rgb(palette.muted)).child(detail))
            .child(
                button((id, index), if pending { "Saving…" } else { action })
                    .w_full()
                    .h(px(arcade::PRIMARY_HEIGHT))
                    .accessibility_label(format!("{action} for {}", link.label))
                    .disabled(view.busy)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        arcade::haptics::trigger(if enabling {
                            arcade::haptics::Haptic::Success
                        } else {
                            arcade::haptics::Haptic::Warning
                        });
                        view.save_grant(&edit, window, cx);
                    })),
            );
    }
    card
}

impl Render for WorkerLinks {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        scroll("worker-links")
            .child(
                arcade::card(palette)
                    .child(div().text_sm().text_color(rgb(palette.muted)).child(
                        "Copy the link from ox host pair --worker-host on the receiving host.",
                    ))
                    .child(
                        button("add-worker-link", "Pair from clipboard")
                            .w_full()
                            .disabled(self.busy)
                            .on_click(cx.listener(|view, _, window, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                view.add_link(window, cx);
                            })),
                    ),
            )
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
                view.child(
                    arcade::banner(palette, Tone::Error, "ERROR", error, cx).child(
                        div().flex().items_center().pr(px(8.)).child(
                            button("dismiss-worker-links-error", "Dismiss")
                                .ghost()
                                .on_click(cx.listener(|view, _, _, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    view.error = None;
                                    cx.notify();
                                })),
                        ),
                    ),
                )
            })
            .when_some(self.notice, |view, notice| {
                view.child(
                    arcade::banner(palette, Tone::Success, "SAVED", notice, cx).child(
                        div().flex().items_center().pr(px(8.)).child(
                            button("dismiss-worker-links-notice", "Dismiss")
                                .ghost()
                                .on_click(cx.listener(|view, _, _, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    view.notice = None;
                                    cx.notify();
                                })),
                        ),
                    ),
                )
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
                    .children(inventory.outgoing.iter().enumerate().map(|(index, link)| {
                        let binding = link.link().filter(|link| inventory.contains(link));
                        arcade::card(palette)
                            .child(title(link.name.clone(), palette))
                            .child(
                                div()
                                    .min_w_0()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_xs()
                                    .truncate()
                                    .text_color(rgb(palette.muted))
                                    .child(link.origin.clone()),
                            )
                            .when_some(binding, |card, binding| {
                                card.child(
                                    button(("remove-worker-link", index), "Remove link")
                                        .danger()
                                        .w_full()
                                        .disabled(self.busy)
                                        .accessibility_label(format!(
                                            "Remove worker link to {}",
                                            link.name
                                        ))
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            arcade::haptics::trigger(
                                                arcade::haptics::Haptic::Warning,
                                            );
                                            view.remove_link(binding.clone(), window, cx);
                                        })),
                                )
                            })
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
