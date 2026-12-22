//! Manage the selected host's worker links. The local and remote controls
//! operate on the host's private registry, independent of desktop pairing.
use super::*;
use ox_desk_core::modes::Level;
use ox_host_web::admin::{self, WorkerGrant, WorkerLinkAction as Action};
use ox_host_web::devices::{HostPause, HostUse, PauseLength, ProjectCheck};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;

#[derive(Deserialize)]
struct Target {
    id: String,
    name: String,
    origin: String,
}
#[derive(Deserialize)]
pub(super) struct Directory {
    hosts: Vec<Target>,
    available: Vec<Target>,
    incoming: Vec<admin::Device>,
    #[serde(default)]
    supports_session_moves: bool,
    #[serde(default)]
    supports_routine_access: bool,
    mode_policy: Option<HostPolicy>,
    host_use: Option<HashMap<String, HostUse>>,
    cleanup: Option<HashMap<String, bool>>,
    paused: Option<HashMap<String, HostPause>>,
    project_checks: Option<HashMap<String, ProjectCheck>>,
}

/// What the command grant of an incoming link means.
pub(super) const COMMANDS_TOOLTIP: &str = "Let this host's agents open shells and run commands here as you, with no further prompt, like a saved SSH key. Every command is recorded in host-commands.log. Off ends its open shells.";
/// Shown when the host predates the command grant.
const OLDER_HOST_COMMANDS: &str = "Update OX on this host to let linked hosts run commands here.";

fn local(request: admin::Request) -> io::Result<admin::Reply> {
    let paths = ox_host_service::Paths::discover()?;
    ox_host_web::access::status(&paths).map_err(io::Error::other)?;
    admin::request(&paths.state_dir, &request)
}
#[derive(Deserialize)]
struct HostCleanupReply {
    cleanup: Option<bool>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct HostUseReply {
    host_use: Option<HostUse>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct LinkChange {
    revoked: Option<bool>,
}
fn call<T: serde::de::DeserializeOwned>(
    host: Option<&SavedHost>,
    command: Action,
) -> io::Result<T> {
    let reply = match host {
        Some(h) => h.settings(json!(command)),
        None => local(admin::Request::WorkerLinks { command })?
            .worker_links
            .ok_or_else(|| io::Error::other("Update the host to manage its worker links.")),
    }?;
    Ok(serde_json::from_value(reply)?)
}
fn directory(host: Option<&SavedHost>) -> io::Result<Directory> {
    call(host, Action::WorkerLinks)
}
/// Redeem the worker role of an invitation on this computer's own host, so
/// it may launch workers on the host that made the invitation.
pub(super) fn link_this_computer(address: String, code: String) -> io::Result<()> {
    call::<serde::de::IgnoredAny>(None, Action::AddWorkerLink { address, code }).map(|_| ())
}
/// The name to show for a linked host: the one this desktop last heard from
/// it, when it is paired here too, otherwise the one saved with the link.
fn name<'a>(target: &'a Target, cx: &'a App) -> &'a str {
    cx.global::<HostDirectory>()
        .0
        .iter()
        .find(|h| h.id == target.id && h.origin == target.origin)
        .map_or(target.name.as_str(), |h| h.name.as_str())
}

impl Hosts {
    pub(in crate::preferences) fn open_worker_links(
        &mut self,
        source: Option<SavedHost>,
        cx: &mut Context<Self>,
    ) {
        self.selected = source;
        self.link_action(Action::WorkerLinks, cx);
    }

    fn link_action(&mut self, command: Action, cx: &mut Context<Self>) {
        let selected = self.selected.clone();
        self.work(cx, move || {
            let mut message = String::new();
            if !matches!(command, Action::WorkerLinks) {
                let result:LinkChange = call(selected.as_ref(), command)?;
                if result.revoked == Some(false) { message = "Removed here. Revoke the incoming link on the other host when it is reachable.".into(); }
            }
            Ok((directory(selected.as_ref())?, message))
        }, |s, (links, message), _| { s.links = Some(links); s.notice = message; })
    }
    fn invite_worker(&mut self, cx: &mut Context<Self>) {
        let selected = self.selected.clone();
        self.work(cx, move || {
            let invite: admin::Pairing = match selected {
                Some(host) => serde_json::from_value(host.settings(json!({"action":"invite_worker_host"}))?)?,
                None => {
                    let paths = ox_host_service::Paths::discover()?;
                    ox_host_web::access::run(&paths, ox_host_web::access::Operation::PairWorker).map_err(io::Error::other)?.host.pairing
                        .ok_or_else(||io::Error::other("The host did not return a worker invitation."))?
                }
            };
            Ok(invite.url)
        }, |s, url, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(url));
            s.notice = "Invitation copied. Paste it in Worker links on the sending host within five minutes. The new link starts with worker launches, memory sync and session moves on; turn any off below once it pairs.".into();
        });
    }
    fn save_host_use(
        &mut self,
        id: String,
        before: HostUse,
        after: HostUse,
        cx: &mut Context<Self>,
    ) {
        let selected = self.selected.clone();
        self.work(
            cx,
            move || {
                let reply: HostUseReply =
                    call(selected.as_ref(), Action::EditHostUse { id, before, after })?;
                if let Some(error) = reply.error {
                    return Err(io::Error::other(error));
                }
                if reply.host_use.is_none() {
                    return Err(io::Error::other(
                        "The host did not save this change. Check the note, refresh, then try again.",
                    ));
                }
                directory(selected.as_ref())
            },
            |s, links, _| {
                s.host_use_editor = None;
                s.links = Some(links);
                s.notice = "Saved.".into();
            },
        );
    }

    fn save_host_pause(
        &mut self,
        id: String,
        before: Option<HostPause>,
        length: Option<PauseLength>,
        cx: &mut Context<Self>,
    ) {
        #[derive(Deserialize)]
        struct Reply {
            status: Option<String>,
            error: Option<String>,
        }
        let selected = self.selected.clone();
        self.work(
            cx,
            move || {
                let reply: Reply = call(
                    selected.as_ref(),
                    Action::EditHostPause { id, before, length },
                )?;
                if let Some(error) = reply.error {
                    return Err(io::Error::other(error));
                }
                if reply.status.as_deref() != Some("applied") {
                    return Err(io::Error::other(
                        "The host did not confirm the pause change.",
                    ));
                }
                directory(selected.as_ref())
            },
            |view, links, _| {
                view.links = Some(links);
                view.notice = "Host availability saved.".into();
            },
        );
    }

    fn choose_project_check(&mut self, id: String, cx: &mut Context<Self>) {
        #[derive(Deserialize)]
        struct Choices {
            projects: Option<Vec<ProjectCheck>>,
            error: Option<String>,
        }
        let selected = self.selected.clone();
        self.work(
            cx,
            move || {
                let reply: Choices = call(selected.as_ref(), Action::ProjectCheckChoices)?;
                if let Some(error) = reply.error {
                    return Err(io::Error::other(error));
                }
                Ok(reply.projects.unwrap_or_default())
            },
            move |view, projects, _| view.project_check_editor = Some((id, projects)),
        );
    }

    fn save_project_check(
        &mut self,
        id: String,
        before: Option<ProjectCheck>,
        project: Option<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        #[derive(Deserialize)]
        struct Reply {
            status: Option<String>,
            error: Option<String>,
        }
        let selected = self.selected.clone();
        self.work(
            cx,
            move || {
                let reply: Reply = call(
                    selected.as_ref(),
                    Action::EditProjectCheck {
                        id,
                        before,
                        project,
                    },
                )?;
                if let Some(error) = reply.error {
                    return Err(io::Error::other(error));
                }
                if reply.status.as_deref() != Some("applied") {
                    return Err(io::Error::other(
                        "The host did not confirm the project check change.",
                    ));
                }
                directory(selected.as_ref())
            },
            |view, links, _| {
                view.links = Some(links);
                view.project_check_editor = None;
                view.notice = "Isolated project check saved.".into();
            },
        );
    }

    fn project_check_controls(
        &self,
        p: Palette,
        id: &str,
        index: usize,
        before: Option<&ProjectCheck>,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut panel = col().gap_2().child(before.map_or_else(
            || "Isolated project check".into(),
            |rule| format!("Isolated Python tests · {}", rule.label),
        ));
        let binding = id.to_owned();
        if let Some((_, projects)) = self
            .project_check_editor
            .as_ref()
            .filter(|(editing, _)| editing == id)
        {
            panel = if projects.is_empty() {
                panel.child("A registered Git project and a supported Linux isolation runtime are required.")
            } else {
                panel.child("Allow Python tests on a committed project snapshot. New ordinary worker launches, shells, moves, memory sync and linked routines become unavailable. Existing workers keep running.")
                    .children(projects.iter().enumerate().map(|(number, project)| {
                        let id = binding.clone();
                        let before = before.cloned();
                        let path = project.project.clone();
                        button(p, format!("choose-isolated-project-{index}-{number}"), project.label.clone(), false, !self.busy,
                            cx.listener(move |view, _, _, cx| view.save_project_check(id.clone(), before.clone(), Some(path.clone()), cx)))
                    }))
            };
            panel.child(button(
                p,
                ("close-isolated-project", index),
                "Close",
                false,
                !self.busy,
                cx.listener(|view, _, _, cx| {
                    view.project_check_editor = None;
                    cx.notify();
                }),
            ))
        } else {
            panel = panel.child(button(
                p,
                ("edit-isolated-project", index),
                if before.is_some() {
                    "Change project"
                } else {
                    "Choose project"
                },
                false,
                !self.busy,
                cx.listener(move |view, _, _, cx| view.choose_project_check(binding.clone(), cx)),
            ));
            if let Some(rule) = before.cloned() {
                let id = id.to_owned();
                panel = panel.child(button(
                    p,
                    ("clear-isolated-project", index),
                    "Remove isolated check",
                    false,
                    !self.busy,
                    cx.listener(move |view, _, _, cx| {
                        view.save_project_check(id.clone(), Some(rule.clone()), None, cx)
                    }),
                ));
            }
            panel
        }
    }

    fn save_host_cleanup(&mut self, id: String, before: bool, cx: &mut Context<Self>) {
        let selected = self.selected.clone();
        self.work(
            cx,
            move || {
                let reply: HostCleanupReply = call(
                    selected.as_ref(),
                    Action::EditHostCleanup {
                        id,
                        before,
                        enabled: !before,
                    },
                )?;
                if let Some(error) = reply.error {
                    return Err(io::Error::other(error));
                }
                if reply.cleanup != Some(!before) {
                    return Err(io::Error::other(
                        "The host did not confirm the disk cleanup change.",
                    ));
                }
                directory(selected.as_ref())
            },
            |view, links, _| {
                view.links = Some(links);
                view.notice = "Disk cleanup access saved.".into();
            },
        );
    }

    fn host_use_controls(
        &self,
        p: Palette,
        id: &str,
        index: usize,
        setting: &HostUse,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut controls =
            col()
                .child("When its agents use this host")
                .child(row().flex_wrap().children(
                    [("Whenever it fits", false), ("Only when named", true)].map(
                        |(label, by_name)| {
                            let id = id.to_owned();
                            let before = setting.clone();
                            kit::choice_button(
                                p,
                                (label, index),
                                label,
                                setting.by_name == by_name,
                                !self.busy && setting.by_name != by_name,
                                cx.listener(move |s, _, _, cx| {
                                    let after = HostUse {
                                        by_name,
                                        ..before.clone()
                                    };
                                    s.save_host_use(id.clone(), before.clone(), after, cx);
                                }),
                            )
                        },
                    ),
                ));
        if let Some((_, input)) = self
            .host_use_editor
            .as_ref()
            .filter(|(editing, _)| editing == id)
        {
            let id = id.to_owned();
            let before = setting.clone();
            let input = input.clone();
            controls = controls
                .child("Shown to agents on this linked host when they look for OX hosts.")
                .child(crate::preferences::rail::form_input(&input, self.busy))
                .child(
                    row()
                        .flex_wrap()
                        .child(button(
                            p,
                            ("save-host-use-note", index),
                            "Save note",
                            false,
                            !self.busy,
                            cx.listener(move |s, _, _, cx| {
                                let note = input.read(cx).value().to_string();
                                let after = HostUse {
                                    note,
                                    ..before.clone()
                                };
                                s.save_host_use(id.clone(), before.clone(), after, cx);
                            }),
                        ))
                        .child(button(
                            p,
                            ("close-host-use-note", index),
                            "Close",
                            false,
                            !self.busy,
                            cx.listener(|s, _, _, cx| {
                                s.host_use_editor = None;
                                cx.notify();
                            }),
                        )),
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
                .child(button(
                    p,
                    ("edit-host-use-note", index),
                    "Edit note for agents",
                    false,
                    !self.busy,
                    cx.listener(move |s, _, window, cx| {
                        s.host_use_editor = Some((
                            id.clone(),
                            field(
                                &note,
                                "When should agents use this host?",
                                false,
                                window,
                                cx,
                            ),
                        ));
                        cx.notify();
                    }),
                ));
        }
        controls
    }

    fn worker_access(
        &mut self,
        id: String,
        before: WorkerGrant,
        after: WorkerGrant,
        cx: &mut Context<Self>,
    ) {
        let selected = self.selected.clone();
        self.work(cx, move || {
            let may_accept_moves = (before.may_accept_moves != after.may_accept_moves)
                .then_some(after.may_accept_moves);
            if before.may_manage_routines != after.may_manage_routines {
                let enabled = after.may_manage_routines;
                match selected.as_ref() {
                    Some(host) => {
                        let result = host.settings(json!({"action":"routine_access", "id":id, "before":before, "enabled":enabled}))?;
                        if let Some(error) = result["error"].as_str() {
                            return Err(io::Error::other(error));
                        }
                    }
                    None => { local(admin::Request::RoutineAccess { id, before, enabled })?; }
                }
                return directory(selected.as_ref());
            }
            match selected.as_ref() {
                Some(host) => {
                    let mut edit = json!({"action":"edit_worker_link", "id":id, "before":before, "may_launch":after.may_launch, "ceiling":after.ceiling, "may_sync_memory":after.may_sync_memory});
                    if let Some(enabled) = may_accept_moves {
                        edit["may_accept_moves"] = enabled.into();
                    }
                    host.settings(edit)?;
                },
                None => {
                    local(admin::Request::WorkerAccess {
                        id, before, may_launch: after.may_launch, ceiling: after.ceiling,
                        may_sync_memory: Some(after.may_sync_memory), may_accept_moves,
                    })?;
                },
            }
            directory(selected.as_ref())
        }, |s, links, _| { s.links = Some(links); });
    }
    /// Turn an incoming link's command grant on or off. Off ends its shells.
    fn command_access(
        &mut self,
        id: String,
        before: WorkerGrant,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let selected = self.selected.clone();
        self.work(
            cx,
            move || {
                match selected.as_ref() {
                    Some(host) => {
                        let result = host
                            .settings(json!({"action":"command_access", "id":id, "before":before, "enabled":enabled}))
                            .map_err(|e| {
                                match e.kind() {
                                    io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported => {
                                        io::Error::other(OLDER_HOST_COMMANDS)
                                    }
                                    io::ErrorKind::PermissionDenied if enabled => io::Error::other(
                                        "Only a device with terminal access on that host can let a linked host run commands there.",
                                    ),
                                    _ => e,
                                }
                            })?;
                        if let Some(error) = result["error"].as_str() {
                            return Err(io::Error::other(error));
                        }
                    }
                    None => {
                        local(admin::Request::CommandAccess { id, before, enabled }).map_err(
                            |e| {
                                if e.to_string().contains("command_access") {
                                    io::Error::other(OLDER_HOST_COMMANDS)
                                } else {
                                    e
                                }
                            },
                        )?;
                    }
                }
                directory(selected.as_ref())
            },
            |s, links, _| s.links = Some(links),
        );
    }
    fn revoke_incoming(&mut self, id: String, cx: &mut Context<Self>) {
        let selected = self.selected.clone();
        self.work(
            cx,
            move || {
                match selected.as_ref() {
                    Some(host) => {
                        host.settings(json!({"action":"revoke_device", "id":id}))?;
                    }
                    None => {
                        local(admin::Request::Revoke { id })?;
                    }
                }
                directory(selected.as_ref())
            },
            |s, links, _| s.links = Some(links),
        );
    }
    pub(super) fn worker_controls(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let mut section = crate::kit::col().gap_2();
        let Some(links) = &self.links else {
            return section.child(overview::setting(
                p,
                "worker-links",
                "Worker links",
                "Manage",
                !self.busy,
                cx.listener(|s, _, _, cx| s.link_action(Action::WorkerLinks, cx)),
            ));
        };
        let source = self
            .selected
            .as_ref()
            .map_or("this computer", |host| host.name.as_str());
        section = section.child(format!("Send workers from {source}"));
        for (i, host) in links.available.iter().enumerate() {
            let id = host.id.clone();
            section = section.child(
                button(
                    p,
                    ("worker-pair-known", i),
                    format!("Allow workers on {}", name(host, cx)),
                    false,
                    !self.busy,
                    cx.listener(move |s, _, _, cx| {
                        s.link_action(Action::LinkPairedHost { host: id.clone() }, cx)
                    }),
                )
                .tooltip(host.origin.clone()),
            );
        }
        for (i, host) in links.hosts.iter().enumerate() {
            let id = host.id.clone();
            section = section.child(if ox_host_web::is_legacy_tailscale(&host.origin) {
                div()
                    .flex()
                    .flex_col()
                    .child(name(host, cx).to_owned())
                    .child(
                        div()
                            .text_size(p.text(crate::appearance::Step::Label))
                            .text_color(rgb(p.warning))
                            .child(ox_host_web::LEGACY_TAILSCALE_HELP),
                    )
            } else {
                div()
                    .flex()
                    .flex_col()
                    .child(format!("{} · Linked", name(host, cx)))
                    .child(
                        div()
                            .text_size(p.text(crate::appearance::Step::Label))
                            .text_color(rgb(p.muted))
                            .child(ox_host_web::short_address(&host.origin)),
                    )
            });
            section = section.child(button(
                p,
                ("worker-remove-outgoing", i),
                "Remove outgoing link",
                false,
                !self.busy,
                cx.listener(move |s, _, _, cx| {
                    s.link_action(Action::RemoveWorkerLink { host: id.clone() }, cx)
                }),
            ));
        }
        section = section
            .child(crate::preferences::layout::field(
                p,
                "Host invitation",
                crate::preferences::rail::form_input(&self.worker_address, self.busy),
            ))
            .child(crate::preferences::layout::field(
                p,
                "Address code",
                crate::preferences::rail::form_input(&self.worker_code, self.busy),
            ))
            .child(button(
                p,
                "worker-pair",
                "Link by invitation or address",
                false,
                !self.busy,
                cx.listener(|s, _, w, cx| {
                    let address = s.worker_address.read(cx).value().trim().to_owned();
                    let code = s.worker_code.read(cx).value().trim().to_owned();
                    let selected = s.selected.clone();
                    let handle = w.window_handle();
                    s.work(
                        cx,
                        move || {
                            call::<serde::de::IgnoredAny>(
                                selected.as_ref(),
                                Action::AddWorkerLink { address, code },
                            )?;
                            directory(selected.as_ref())
                        },
                        move |s, links, cx| {
                            s.links = Some(links);
                            let fields = [s.worker_address.clone(), s.worker_code.clone()];
                            let _ = handle.update(cx, |_, w, cx| {
                                for f in fields {
                                    f.update(cx, |v, cx| v.set_value("", w, cx));
                                }
                            });
                        },
                    );
                }),
            ))
            .child(button(
                p,
                "worker-invitation",
                "Copy invitation for an incoming worker host",
                false,
                !self.busy,
                cx.listener(|s, _, _, cx| s.invite_worker(cx)),
            ));
        for (i, incoming) in links.incoming.iter().enumerate() {
            let Some(before) = incoming.worker.clone() else {
                continue;
            };
            let id = incoming.id.clone();
            let grant = before.clone();
            let pause = links
                .paused
                .as_ref()
                .and_then(|paused| paused.get(&id))
                .copied();
            section = section
                .child(incoming.label.clone())
                .when_some(
                    links.host_use.as_ref().and_then(|entries| entries.get(&id)),
                    |section, setting| {
                        section.child(self.host_use_controls(p, &id, i, setting, cx))
                    },
                )
                .when(links.paused.is_some() && (grant.may_launch || pause.is_some()), |section| {
                    let choices: &[(&str, Option<PauseLength>)] = if pause.is_some() {
                        &[("Resume now", None)]
                    } else {
                        &[("Pause 1 hour", Some(PauseLength::Hour)), ("Pause 1 day", Some(PauseLength::Day)),
                          ("Pause until resumed", Some(PauseLength::UntilResumed))]
                    };
                    section.child("Pause worker launches").when_some(pause, |section, pause| section.child(pause.label()))
                        .child(row().flex_wrap().children(choices.iter().map(|&(label, length)| {
                            let id = id.clone();
                            button(p, (label, i), label.to_owned(), false, !self.busy, cx.listener(move |s, _, _, cx| {
                                s.save_host_pause(id.clone(), pause, length, cx);
                            }))
                        })))
                })
                .when_some(links.cleanup.as_ref().and_then(|entries| entries.get(&id)).copied(), |section, enabled| {
                    let id = id.clone();
                    section.child(kit::choice_button(
                        p, ("worker-cleanup", i),
                        if enabled { "Automatic disk cleanup · On" } else { "Automatic disk cleanup · Off" },
                        enabled, !self.busy,
                        cx.listener(move |s, _, _, cx| s.save_host_cleanup(id.clone(), enabled, cx)),
                    ).tooltip("Allows this link to remove unused OX packages. Keeps the active, rollback and staged releases."))
                })
                .when_some(links.project_checks.as_ref(), |section, checks| {
                    section.child(self.project_check_controls(p, &id, i, checks.get(&id), cx))
                })
                .child(kit::choice_button(
                    p,
                    ("worker-enabled", i),
                    if grant.may_launch {
                        "Allow worker launches · On"
                    } else {
                        "Allow worker launches · Off"
                    },
                    grant.may_launch,
                    !self.busy && pause.is_none(),
                    cx.listener(move |s, _, _, cx| {
                        s.worker_access(
                            id.clone(),
                            grant.clone(),
                            WorkerGrant {
                                may_launch: !grant.may_launch,
                                ..grant.clone()
                            },
                            cx,
                        )
                    }),
                ));
            {
                let id = incoming.id.clone();
                let grant = before.clone();
                section = section.child(
                    kit::choice_button(
                        p,
                        ("worker-commands", i),
                        if grant.may_run_commands {
                            "Allow commands · On"
                        } else {
                            "Allow commands · Off"
                        },
                        grant.may_run_commands,
                        !self.busy,
                        cx.listener(move |s, _, _, cx| {
                            s.command_access(id.clone(), grant.clone(), !grant.may_run_commands, cx)
                        }),
                    )
                    .tooltip(COMMANDS_TOOLTIP),
                );
            }
            if links.supports_session_moves {
                let id = incoming.id.clone();
                let grant = before.clone();
                section = section.child(kit::choice_button(
                    p,
                    ("worker-accept-moves", i),
                    if grant.may_accept_moves { "Allow session moves · On" } else { "Allow session moves · Off" },
                    grant.may_accept_moves,
                    !self.busy,
                    cx.listener(move |s, _, _, cx| {
                        s.worker_access(id.clone(), grant.clone(), WorkerGrant {
                            may_accept_moves: !grant.may_accept_moves, ..grant.clone()
                        }, cx)
                    }),
                ).tooltip("Let this host send a conversation and its working files here when you move a session."));
            }
            let id = incoming.id.clone();
            let grant = before.clone();
            section = section.child(kit::choice_button(
                p,
                ("worker-memory-sync", i),
                if grant.may_sync_memory {
                    "Allow memory sync · On"
                } else {
                    "Allow memory sync · Off"
                },
                grant.may_sync_memory,
                !self.busy,
                cx.listener(move |s, _, _, cx| {
                    s.worker_access(
                        id.clone(),
                        grant.clone(),
                        WorkerGrant {
                            may_sync_memory: !grant.may_sync_memory,
                            ..grant.clone()
                        },
                        cx,
                    )
                }),
            ));
            if links.supports_routine_access {
                let id = incoming.id.clone();
                let grant = before.clone();
                section = section.child(
                    kit::choice_button(
                        p,
                        ("worker-routine-access", i),
                        if grant.may_manage_routines {
                            "Routine access · On"
                        } else {
                            "Routine access · Off"
                        },
                        grant.may_manage_routines,
                        !self.busy,
                        cx.listener(move |s, _, _, cx| {
                            s.worker_access(
                                id.clone(),
                                grant.clone(),
                                WorkerGrant {
                                    may_manage_routines: !grant.may_manage_routines,
                                    ..grant.clone()
                                },
                                cx,
                            )
                        }),
                    )
                    .tooltip(
                        "Let this host read and manage routines here within its access ceiling.",
                    ),
                );
            }
            let mut limits = div().flex().gap_2().flex_wrap();
            for level in Level::ALL {
                let id = incoming.id.clone();
                let before = before.clone();
                limits = limits.child(kit::choice_button(
                    p,
                    format!("worker-ceiling-{i}-{}", level.name()),
                    match level {
                        Level::Read => "Read",
                        Level::Write => "Write",
                        Level::Classifier => "Auto-review",
                        Level::Yolo => "YOLO",
                    },
                    before.ceiling == level,
                    !self.busy,
                    cx.listener(move |s, _, _, cx| {
                        s.worker_access(
                            id.clone(),
                            before.clone(),
                            WorkerGrant {
                                ceiling: level,
                                ..before.clone()
                            },
                            cx,
                        )
                    }),
                ));
            }
            let id = incoming.id.clone();
            section = section.child("Maximum worker mode").child(limits);
            if before.may_launch
                && before.ceiling == Level::Yolo
                && let Some(policy) = links.mode_policy
            {
                section = section.child(format!(
                    "{} · {}",
                    policy.label(),
                    policy.linked_yolo_description()
                ));
            }
            section = section.child(button(
                p,
                ("revoke-worker", i),
                "Revoke incoming link",
                false,
                !self.busy,
                cx.listener(move |s, _, _, cx| s.revoke_incoming(id.clone(), cx)),
            ));
        }
        section.child(button(
            p,
            "worker-links-refresh",
            "Refresh links",
            false,
            !self.busy,
            cx.listener(|s, _, _, cx| s.link_action(Action::WorkerLinks, cx)),
        ))
    }
}
