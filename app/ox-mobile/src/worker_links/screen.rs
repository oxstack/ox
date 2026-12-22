use super::{GrantEdit, GrantKind, Incoming, Inventory, Link, LinkEdit};
use crate::{
    arcade::{self, Palette, Tone},
    keyboard_on_tap,
    mobile::{Mobile, button, hide_keyboard_now, keyboard, scroll},
};
use gpui::{
    AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _,
    button::ButtonVariants as _,
    input::{Input, InputState},
};
use ox_desk_core::modes::Level;
use ox_host_web::{
    client::{self, PairedClient},
    devices::{HostPause, HostUse, PauseLength, ProjectCheck},
};
use serde_json::json;
use std::io::ErrorKind;

struct NoteEditor {
    link: String,
    input: Entity<InputState>,
    _keyboard: Subscription,
}

pub(crate) struct WorkerLinks {
    client: PairedClient,
    inventory: Option<Inventory>,
    pending: Option<GrantEdit>,
    host_use_editor: Option<NoteEditor>,
    project_check_editor: Option<(String, Vec<ProjectCheck>)>,
    invitation: Option<String>,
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
            host_use_editor: None,
            project_check_editor: None,
            invitation: None,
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

    fn save_host_use(
        &mut self,
        id: String,
        before: HostUse,
        after: HostUse,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        self.notice = None;
        let client = self.client.clone();
        let task = cx.background_spawn(async move {
            let runtime = client::runtime().map_err(|_| "Could not connect to the host.")?;
            runtime.block_on(async move {
                let reply = client
                    .settings(json!({
                        "action":"edit_host_use", "id":id, "before":before, "after":after
                    }))
                    .await
                    .map_err(|_| "Could not confirm the save. Refresh the link before retrying.")?;
                let saved: HostUse = serde_json::from_value(reply["host_use"].clone()).map_err(
                    |_| "The host did not save this change. Check the note, refresh, then try again.",
                )?;
                Ok::<_, &'static str>((id, saved))
            })
        });
        self._request = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, _, cx| {
                view.busy = false;
                match result {
                    Ok((id, value)) => {
                        if let Some(entries) = view
                            .inventory
                            .as_mut()
                            .and_then(|inventory| inventory.host_use.as_mut())
                        {
                            entries.insert(id, value);
                        }
                        if view.host_use_editor.take().is_some() {
                            hide_keyboard_now();
                        }
                        view.notice = Some("Saved.");
                    }
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn save_host_pause(
        &mut self,
        id: String,
        before: Option<HostPause>,
        length: Option<PauseLength>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        self.notice = None;
        let client = self.client.clone();
        let task = cx.background_spawn(async move {
            let runtime = client::runtime().map_err(|_| "Could not connect to the host.")?;
            runtime.block_on(async move {
                let reply = client
                    .settings(json!({
                        "action":"edit_host_pause","id":id,"before":before,"length":length
                    }))
                    .await
                    .map_err(
                        |_| "Could not confirm the pause. Refresh the link before retrying.",
                    )?;
                if reply["status"] != "applied" {
                    return Err(
                        "The host refused the pause change. Refresh the link before retrying.",
                    );
                }
                read_inventory(&client).await
            })
        });
        self._request = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, _, cx| {
                view.busy = false;
                match result {
                    Ok(inventory) => {
                        view.inventory = Some(inventory);
                        view.notice = Some("Host availability saved.");
                    }
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn choose_project_check(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let client = self.client.clone();
        let task = cx.background_spawn(async move {
            let runtime = client::runtime().map_err(|_| "Could not connect to the host.")?;
            runtime.block_on(async move {
                let reply = client
                    .settings(json!({"action":"project_check_choices"}))
                    .await
                    .map_err(|_| "Could not load projects from the host.")?;
                serde_json::from_value::<Vec<ProjectCheck>>(reply["projects"].clone())
                    .map_err(|_| "Could not load projects from the host.")
            })
        });
        self._request = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, _, cx| {
                view.busy = false;
                match result {
                    Ok(projects) => view.project_check_editor = Some((id, projects)),
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn save_project_check(
        &mut self,
        id: String,
        before: Option<ProjectCheck>,
        project: Option<std::path::PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let client = self.client.clone();
        let task = cx.background_spawn(async move {
            let runtime = client::runtime().map_err(|_| "Could not connect to the host.")?;
            runtime.block_on(async move {
                let reply = client.settings(json!({"action":"edit_project_check","id":id,"before":before,"project":project})).await
                    .map_err(|_| "Could not confirm the save. Refresh the link before retrying.")?;
                if reply["status"] != "applied" {
                    return Err("The host refused the project check change. Refresh the link before retrying.");
                }
                read_inventory(&client).await
            })
        });
        self._request = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, _, cx| {
                view.busy = false;
                match result {
                    Ok(inventory) => {
                        view.inventory = Some(inventory);
                        view.project_check_editor = None;
                        view.notice = Some("Isolated project check saved.");
                    }
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn save_host_cleanup(
        &mut self,
        id: String,
        before: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        self.notice = None;
        let client = self.client.clone();
        let task = cx.background_spawn(async move {
            let runtime = client::runtime().map_err(|_| "Could not connect to the host.")?;
            runtime.block_on(async move {
                let reply = client.settings(json!({
                    "action":"edit_host_cleanup", "id":id, "before":before, "enabled":!before
                })).await.map_err(|_| "Could not confirm the save. Refresh the link before retrying.")?;
                if reply["cleanup"].as_bool() != Some(!before) {
                    return Err("The host did not confirm the disk cleanup change. Refresh the link before retrying.");
                }
                Ok((id, !before))
            })
        });
        self._request = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, _, cx| {
                view.busy = false;
                match result {
                    Ok((id, value)) => {
                        if let Some(entries) = view
                            .inventory
                            .as_mut()
                            .and_then(|inventory| inventory.cleanup.as_mut())
                        {
                            entries.insert(id, value);
                        }
                        view.notice = Some("Disk cleanup access saved.");
                    }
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

    fn revoke_incoming(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.inventory.as_ref().is_some_and(|inventory| {
            inventory
                .incoming
                .iter()
                .any(|row| row.id.as_deref() == Some(id.as_str()))
        }) {
            self.change_link(LinkEdit::RevokeIncoming(id), window, cx);
        }
    }

    fn invite_worker_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        self.notice = None;
        self.invitation = None;
        let client = self.client.clone();
        let task = cx.background_spawn(async move {
            let runtime = client::runtime().map_err(|_| LOAD_FAILED)?;
            runtime.block_on(async {
                let reply = client
                    .settings(json!({"action": "invite_worker_host"}))
                    .await
                    .map_err(|_| "Could not create a worker host invitation.")?;
                reply["url"]
                    .as_str()
                    .filter(|url| !url.trim().is_empty())
                    .map(str::to_owned)
                    .ok_or("Host did not return a worker invitation link.")
            })
        });
        self._request = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |view, _, cx| {
                view.busy = false;
                match result {
                    Ok(url) => {
                        let copied = crate::turn_review::write_clipboard(&url);
                        #[cfg(target_os = "android")]
                        if copied {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(url.clone()));
                        }
                        view.invitation = Some(url);
                        view.notice = Some(if copied {
                            "Worker host invitation copied to clipboard."
                        } else {
                            "Worker host invitation created."
                        });
                    }
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        }));
        cx.notify();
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
                                (GrantKind::Launch, true) => "Worker launches are allowed for this link.",
                                (GrantKind::Launch, false) => "Worker launches are disabled for this link.",
                                (GrantKind::Ceiling(_), _) => "Permission ceiling updated for this link.",
                                (GrantKind::Memory, true) => "Memory sync is allowed for this link.",
                                (GrantKind::Memory, false) => "Memory sync is disabled for this link.",
                                (GrantKind::Moves, true) => "Session moves are allowed for this link.",
                                (GrantKind::Moves, false) => "Session moves are disabled for this link.",
                                (GrantKind::Routines, true) => "Routine access is allowed for this link.",
                                (GrantKind::Routines, false) => "Routine access is disabled for this link.",
                                (GrantKind::Commands, true) => "This link's agents may now run commands on this host.",
                                (GrantKind::Commands, false) => "Commands are off for this link. Its open shells were ended.",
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

fn host_use_controls(
    view: &WorkerLinks,
    id: &str,
    index: usize,
    setting: &HostUse,
    palette: Palette,
    cx: &mut Context<WorkerLinks>,
) -> gpui::Div {
    let choices =
        [("Whenever it fits", false), ("Only when named", true)].map(|(label, by_name)| {
            let id = id.to_owned();
            let before = setting.clone();
            button((label, index), label)
                .selected(setting.by_name == by_name)
                .disabled(view.busy || setting.by_name == by_name)
                .on_click(cx.listener(move |view, _, window, cx| {
                    let after = HostUse {
                        by_name,
                        ..before.clone()
                    };
                    view.save_host_use(id.clone(), before.clone(), after, window, cx);
                }))
        });
    let mut controls = div()
        .flex()
        .flex_col()
        .gap_2()
        .child(title("When its agents use this host", palette))
        .child(div().flex().flex_wrap().gap_2().children(choices));
    if let Some(editor) = view
        .host_use_editor
        .as_ref()
        .filter(|editor| editor.link == id)
    {
        let id = id.to_owned();
        let before = setting.clone();
        let input = editor.input.clone();
        controls = controls
            .child("Shown to agents on this linked host when they look for OX hosts.")
            .child(keyboard_on_tap(
                Input::new(&input)
                    .min_h(px(arcade::TOUCH_TARGET))
                    .disabled(view.busy),
                input.read(cx).focus_handle(cx),
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        button(("save-host-use", index), "Save note")
                            .disabled(view.busy)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                let after = HostUse {
                                    note: input.read(cx).value().to_string(),
                                    ..before.clone()
                                };
                                view.save_host_use(id.clone(), before.clone(), after, window, cx);
                            })),
                    )
                    .child(
                        button(("close-host-use", index), "Close")
                            .disabled(view.busy)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.host_use_editor = None;
                                hide_keyboard_now();
                                cx.notify();
                            })),
                    ),
            );
    } else {
        let id = id.to_owned();
        let note = setting.note.clone();
        controls = controls
            .child(if note.is_empty() {
                "Note for agents · None".into()
            } else {
                format!("Note for agents · {note}")
            })
            .child(
                button(("edit-host-use", index), "Edit note for agents")
                    .disabled(view.busy)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        let input = cx.new(|cx| {
                            InputState::new(window, cx)
                                .default_value(note.clone())
                                .placeholder("When should agents use this host?")
                        });
                        let focus = input.read(cx).focus_handle(cx);
                        let subscription =
                            cx.subscribe_in(&input, window, |_, _, event, window, cx| {
                                keyboard(event, window, cx);
                            });
                        view.host_use_editor = Some(NoteEditor {
                            link: id.clone(),
                            input,
                            _keyboard: subscription,
                        });
                        window.on_next_frame(move |window, cx| focus.focus(window, cx));
                        cx.notify();
                    })),
            );
    }
    controls
}

fn project_check_controls(
    view: &WorkerLinks,
    id: &str,
    index: usize,
    before: Option<&ProjectCheck>,
    palette: Palette,
    cx: &mut Context<WorkerLinks>,
) -> gpui::Div {
    let mut panel = div().flex().flex_col().gap_2().child(title(
        before.map_or_else(
            || "Isolated project check".into(),
            |rule| format!("Isolated Python tests · {}", rule.label),
        ),
        palette,
    ));
    let binding = id.to_owned();
    if let Some((_, projects)) = view
        .project_check_editor
        .as_ref()
        .filter(|(editing, _)| editing == id)
    {
        panel = if projects.is_empty() {
            panel.child(
                "A registered Git project and a supported Linux isolation runtime are required.",
            )
        } else {
            panel.child("Allow Python tests on a committed project snapshot. Turns off new worker launches, shell, moves, memory sync and routines. Existing workers keep running.")
                .children(projects.iter().enumerate().map(|(number, project)| {
                    let id = binding.clone();
                    let before = before.cloned();
                    let path = project.project.clone();
                    button(format!("choose-project-check-{index}-{number}"), project.label.clone()).disabled(view.busy)
                        .on_click(cx.listener(move |view, _, window, cx| view.save_project_check(id.clone(), before.clone(), Some(path.clone()), window, cx)))
                }))
        };
        panel.child(
            button(("close-project-check", index), "Close")
                .disabled(view.busy)
                .on_click(cx.listener(|view, _, _, cx| {
                    view.project_check_editor = None;
                    cx.notify();
                })),
        )
    } else {
        panel = panel.child(
            button(
                ("edit-project-check", index),
                if before.is_some() {
                    "Change project"
                } else {
                    "Choose project"
                },
            )
            .disabled(view.busy)
            .on_click(cx.listener(move |view, _, window, cx| {
                view.choose_project_check(binding.clone(), window, cx)
            })),
        );
        if let Some(rule) = before.cloned() {
            let id = id.to_owned();
            panel = panel.child(
                button(("clear-project-check", index), "Remove isolated check")
                    .disabled(view.busy)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.save_project_check(id.clone(), Some(rule.clone()), None, window, cx)
                    })),
            );
        }
        panel
    }
}

fn incoming(
    link: &Incoming,
    index: usize,
    inventory: &Inventory,
    view: &WorkerLinks,
    cx: &mut Context<WorkerLinks>,
) -> gpui::Div {
    let palette = Palette::get(cx);
    let pause = link
        .id
        .as_deref()
        .and_then(|id| inventory.paused.as_ref()?.get(id))
        .copied();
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
                    if grant.may_run_commands {
                        Tone::Warning
                    } else {
                        Tone::Muted
                    },
                    if grant.may_run_commands {
                        "COMMANDS ON"
                    } else {
                        "COMMANDS OFF"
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
    if let Some((id, setting)) = link.id.as_deref().and_then(|id| {
        inventory
            .host_use
            .as_ref()?
            .get(id)
            .map(|setting| (id, setting))
    }) {
        card = card.child(host_use_controls(view, id, index, setting, palette, cx));
    }
    if let Some(id) = link
        .id
        .as_ref()
        .filter(|_| inventory.paused.is_some() && (grant.may_launch || pause.is_some()))
    {
        let choices: &[(&str, Option<PauseLength>)] = if pause.is_some() {
            &[("Resume now", None)]
        } else {
            &[
                ("Pause 1 hour", Some(PauseLength::Hour)),
                ("Pause 1 day", Some(PauseLength::Day)),
                ("Pause until resumed", Some(PauseLength::UntilResumed)),
            ]
        };
        card = card
            .child(title("Pause worker launches", palette))
            .when_some(pause, |card, pause| card.child(pause.label()))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(choices.iter().map(|&(label, length)| {
                        let id = id.clone();
                        button((label, index), label)
                            .disabled(view.busy)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.save_host_pause(id.clone(), pause, length, window, cx)
                            }))
                    })),
            );
    }
    if let Some((id, enabled)) = link.id.clone().and_then(|id| {
        inventory
            .cleanup
            .as_ref()?
            .get(&id)
            .copied()
            .map(|enabled| (id, enabled))
    }) {
        card = card
            .child(
                button(
                    ("automatic-cache-cleanup", index),
                    if enabled {
                        "Automatic disk cleanup · On"
                    } else {
                        "Automatic disk cleanup · Off"
                    },
                )
                .selected(enabled)
                .disabled(view.busy)
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.save_host_cleanup(id.clone(), enabled, window, cx)
                })),
            )
            .child(
                div().text_xs().text_color(rgb(palette.muted)).child(
                    "Unused OX packages only. Keeps the active, rollback and staged releases.",
                ),
            );
    }
    if let Some((id, checks)) = link.id.as_deref().zip(inventory.project_checks.as_ref()) {
        card = card.child(project_check_controls(
            view,
            id,
            index,
            checks.get(id),
            palette,
            cx,
        ));
    }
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
    // Permission ceiling choices.
    let mut ceiling_row = div().flex().flex_wrap().gap_2();
    let mut has_ceiling_controls = false;
    for (level_index, level) in Level::ALL.into_iter().enumerate() {
        let Some(edit) = link
            .grant_edit(GrantKind::Ceiling(level))
            .filter(|edit| inventory.matches(edit))
        else {
            continue;
        };
        has_ceiling_controls = true;
        let selected = grant.ceiling == level;
        ceiling_row = ceiling_row.child(
            button(("worker-ceiling", index * 8 + level_index), level.name())
                .selected(selected)
                .disabled(view.busy)
                .on_click(cx.listener(move |view, _, window, cx| {
                    if !selected {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        view.save_grant(&edit, window, cx);
                    }
                })),
        );
    }
    if has_ceiling_controls {
        card = card
            .child(arcade::eyebrow(
                palette,
                Tone::Accent,
                "PERMISSION CEILING",
                cx,
            ))
            .child(ceiling_row);
    }
    for kind in [
        GrantKind::Launch,
        GrantKind::Commands,
        GrantKind::Memory,
        GrantKind::Moves,
        GrantKind::Routines,
    ] {
        if kind == GrantKind::Launch && pause.is_some() {
            continue;
        }
        if kind == GrantKind::Moves && !inventory.supports_session_moves {
            continue;
        }
        if kind == GrantKind::Routines && !inventory.supports_routine_access {
            continue;
        }
        let Some(edit) = link.grant_edit(kind).filter(|edit| inventory.matches(edit)) else {
            continue;
        };
        let enabling = edit.enabled();
        let (id, action, detail) = match (kind, enabling) {
            (GrantKind::Launch, true) => (
                "save-worker-launch",
                "Allow worker launches",
                "Let this linked host start background workers on this machine within its permission ceiling.",
            ),
            (GrantKind::Launch, false) => (
                "save-worker-launch",
                "Disable worker launches",
                "Stop this linked host from launching new workers here.",
            ),
            (GrantKind::Commands, true) => (
                "save-host-commands",
                "Allow commands",
                "Let this linked host's agents open shells here and run commands as you, with no further prompt, like a saved SSH key. This host records every command. Only a phone with terminal access on this host can turn this on.",
            ),
            (GrantKind::Commands, false) => (
                "save-host-commands",
                "Turn off commands",
                "Stop this linked host's agents from running commands here and end the shells they have open.",
            ),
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
            (GrantKind::Moves, true) => (
                "save-session-moves",
                "Allow session moves",
                "Let this linked host move conversations onto this machine.",
            ),
            (GrantKind::Moves, false) => (
                "save-session-moves",
                "Disable session moves",
                "Stop accepting conversation moves from this linked host.",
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
            (GrantKind::Ceiling(_), _) => unreachable!(),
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
    if let Some(revoke_id) = link.id.clone().filter(|id| !id.trim().is_empty()) {
        card = card.child(
            button(("revoke-incoming-worker", index), "Revoke incoming link")
                .danger()
                .w_full()
                .disabled(view.busy)
                .accessibility_label(format!("Revoke incoming worker link {}", link.label))
                .on_click(cx.listener(move |view, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
                    view.revoke_incoming(revoke_id.clone(), window, cx);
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
                        "Link two hosts so agents on one can start work on the other. To let a host run commands here, create its code under Paired devices.",
                    ))
                    .child(
                        button("add-worker-link", "Pair from clipboard")
                            .w_full()
                            .disabled(self.busy)
                            .on_click(cx.listener(|view, _, window, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                view.add_link(window, cx);
                            })),
                    )
                    .child(
                        button("invite-worker-host", "Create worker host invitation")
                            .w_full()
                            .disabled(self.busy)
                            .on_click(cx.listener(|view, _, window, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                view.invite_worker_host(window, cx);
                            })),
                    )
                    .when_some(self.invitation.clone(), |card, url| {
                        let copy = url.clone();
                        card.child(arcade::mono_well(palette, cx).child(url))
                            .child(
                                button("copy-worker-invitation", "Copy invitation link")
                                    .w_full()
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        let copied = crate::turn_review::write_clipboard(&copy);
                                        #[cfg(target_os = "android")]
                                        if copied {
                                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                                copy.clone(),
                                            ));
                                        }
                                        view.notice = Some(if copied {
                                            "Worker host invitation copied to clipboard."
                                        } else {
                                            "Could not copy invitation."
                                        });
                                        cx.notify();
                                    })),
                            )
                    }),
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
                view.child(arcade::section_rule(palette, "THIS HOST CAN USE", cx))
                    .when(inventory.outgoing.is_empty(), |view| {
                        view.child(
                            arcade::card(palette).child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(palette.muted))
                                    .child("No linked hosts yet. Copy an invitation from another host, then tap Pair from clipboard."),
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
                    .child(arcade::section_rule(palette, "CAN USE THIS HOST", cx))
                    .when(inventory.incoming.is_empty(), |view| {
                        view.child(
                            arcade::card(palette).child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(palette.muted))
                                    .child("No other host can start work here. Create an invitation to allow one."),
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
