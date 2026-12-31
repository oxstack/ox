mod add;
mod overview;
mod worker_links;
use super::rail::SearchField;
use crate::{
    appearance::{Palette, Step},
    kit::{self, button, col, field, row},
    platform::hosts::{self, KeyReview, SavedHost},
};
use gpui::{prelude::*, *};
use gpui_component::input::InputState;
use ox_desk_core::host_policy::HostPolicy;
use ox_host_web::host_profile::{Edit, HostProfile};
use ox_host_web::host_service::Status as HostServiceStatus;
use ox_host_web::host_updates::{Channel, Command, Mode, Status};
use ox_host_web::push_service::{self, PushService};
use std::io;

/// The operator asked to change the order of their hosts, which Appearance &
/// input → All hosts overview edits.
pub(crate) struct ShowHostOrder;
/// Whether the link to the host order can open it now.
pub(crate) type OrderLink = std::rc::Rc<dyn Fn(&App) -> bool>;
impl EventEmitter<ShowHostOrder> for Hosts {}

/// Open the page of Settings that holds this setting.
pub(crate) struct OpenSetting(pub(super) SearchField);
impl EventEmitter<OpenSetting> for Hosts {}

/// A row that shows its value and opens its choices below.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Row {
    Previews,
    WorktreeHooks,
    StartingMode,
    Push,
}

pub(crate) struct Hosts {
    links: Option<worker_links::Directory>,
    /// The setting Settings' filter found on this page.
    pub(super) search: Option<(SearchField, ScrollAnchor)>,
    /// The host Settings is open on, when this page is part of it: its other
    /// settings have a page of their own there.
    pub(super) settings_of: Option<Option<String>>,
    /// The row whose choices are shown.
    open: Option<Row>,
    worker_address: Entity<InputState>,
    worker_code: Entity<InputState>,
    host_use_editor: Option<(String, Entity<InputState>)>,
    project_check_editor: Option<(String, Vec<ox_host_web::devices::ProjectCheck>)>,
    address: Entity<InputState>,
    /// Also let this computer's host run workers on the host being added.
    link_workers: bool,
    profile_fields: Option<(HostProfile, Entity<InputState>, Entity<InputState>)>,
    ssh_alias_editor: Option<(String, Entity<InputState>, Option<String>)>,
    hosts: Vec<SavedHost>,
    selected: Option<SavedHost>,
    policy: Option<HostPolicy>,
    file_preview: Option<ox_desk_core::settings_protocol::workspace_preview::Status>,
    worktree_hooks: Option<ox_desk_core::settings_protocol::worktree_hooks::Status>,
    push: Option<PushService>,
    pairing: bool,
    pair_policy: Option<HostPolicy>,
    choosing_pair_policy: bool,
    host_service: Option<HostServiceStatus>,
    selection_gen: u64,
    status: Option<Status>,
    review: Option<KeyReview>,
    busy: bool,
    notice: String,
    failed: bool,
    _directory: Subscription,
    _order: Subscription,
    /// Whether the link to the host order can open it now. Settings always
    /// can; the workspace's own Hosts page needs a host to open Settings on.
    order_link: Option<OrderLink>,
}
impl Hosts {
    pub fn new(w: &mut Window, cx: &mut Context<Self>) -> Self {
        let loaded = hosts::list();
        Self {
            links: None,
            search: None,
            settings_of: None,
            open: None,
            worker_address: field("", "Host invitation or host URL", false, w, cx),
            worker_code: field("", "Code (for a host URL)", true, w, cx),
            host_use_editor: None,
            project_check_editor: None,
            profile_fields: None,
            ssh_alias_editor: None,
            address: field("", "Invitation link, or the host’s address", false, w, cx),
            link_workers: true,
            _directory: cx.observe_global::<HostDirectory>(|s, cx| {
                // Names the hosts report on connect replace the saved ones.
                let current = &cx.global::<HostDirectory>().0;
                for host in &mut s.hosts {
                    if let Some(named) = current.iter().find(|h| h.same_pairing(host)) {
                        host.name = named.name.clone();
                    }
                }
                cx.notify();
            }),
            // The roster follows the operator's host order.
            _order: cx.observe_global::<crate::app::overview::Settings>(|_, cx| cx.notify()),
            order_link: None,
            notice: loaded
                .as_ref()
                .err()
                .map(ToString::to_string)
                .unwrap_or_default(),
            pairing: cx.global::<crate::app::ClientOnly>().0
                && loaded.as_ref().is_ok_and(Vec::is_empty),
            hosts: loaded.unwrap_or_default(),
            selected: None,
            policy: None,
            file_preview: None,
            worktree_hooks: None,
            push: None,
            pair_policy: None,
            choosing_pair_policy: false,
            host_service: (!cx.global::<crate::app::ClientOnly>().0)
                .then(ox_host_web::host_service::status_for_reply),
            selection_gen: 0,
            status: None,
            review: None,
            busy: false,
            failed: false,
        }
    }
    fn work<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        job: impl FnOnce() -> io::Result<T> + Send + 'static,
        apply: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.notice.clear();
        self.failed = false;
        let target = self.selected.as_ref().map(|host| host.name.clone());
        let job = cx.background_spawn(async move { job() });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |s, cx| {
                s.busy = false;
                match result {
                    Ok(value) => apply(s, value, cx),
                    Err(e) => {
                        s.failed = true;
                        s.notice = match target {
                            Some(host) => format!("{host} · {e}"),
                            None => e.to_string(),
                        };
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    pub(super) fn can_open_local_startup(&self) -> bool {
        !self.busy
    }

    pub(super) fn open_local_startup(&mut self, cx: &mut Context<Self>) {
        if self.selected.is_some() && !self.busy {
            self.select(None, cx);
        }
    }

    pub(super) fn refresh_local_service(&mut self, cx: &mut Context<Self>) {
        if self.selected.is_none() && !cx.global::<crate::app::ClientOnly>().0 {
            self.host_service = Some(ox_host_web::host_service::status_for_reply());
            cx.notify();
        }
    }
    /// Offer the link to the host order only while `offered` holds.
    pub(crate) fn offer_order_link(&mut self, offered: OrderLink) {
        self.order_link = Some(offered);
    }

    pub(crate) fn select(&mut self, host: Option<SavedHost>, cx: &mut Context<Self>) {
        self.links = None;
        self.host_use_editor = None;
        self.project_check_editor = None;
        self.selected = host;
        self.open = None;
        self.policy = None;
        self.file_preview = None;
        self.worktree_hooks = None;
        self.push = None;
        self.profile_fields = None;
        self.host_service = None;
        self.selection_gen = self.selection_gen.wrapping_add(1);
        self.status = None;
        self.review = None;
        self.ssh_alias_editor = None;
        self.load_host_overview(cx);
    }
    fn change_file_preview(&mut self, enabled: Option<bool>, cx: &mut Context<Self>) {
        let link = self.selected.clone().map_or(
            crate::platform::HostLink::Local,
            crate::platform::HostLink::Remote,
        );
        let generation = self.selection_gen;
        self.work(
            cx,
            move || link.workspace_preview_setting(enabled),
            move |s, status, _| {
                if s.selection_gen == generation {
                    s.file_preview = Some(status);
                }
            },
        );
    }

    fn change_worktree_hooks(&mut self, enabled: Option<bool>, cx: &mut Context<Self>) {
        let link = self.selected.clone().map_or(
            crate::platform::HostLink::Local,
            crate::platform::HostLink::Remote,
        );
        let generation = self.selection_gen;
        self.work(
            cx,
            move || link.worktree_hooks_setting(enabled),
            move |s, status, _| {
                if s.selection_gen == generation {
                    s.worktree_hooks = Some(status);
                }
            },
        );
    }

    /// Whether host name or labels were edited and not saved.
    pub(super) fn unsaved(&self, cx: &App) -> bool {
        self.profile_fields
            .as_ref()
            .is_some_and(|(profile, name, labels)| {
                name.read(cx).value().trim() != profile.name
                    || labels.read(cx).value().as_ref() != profile.labels.join(", ")
            })
    }

    /// Whether a form here has text or a review that closing the page would lose.
    pub(crate) fn holds_draft(&self, cx: &App) -> bool {
        self.unsaved(cx)
            || self.review.is_some()
            || self.host_use_editor.is_some()
            || self.ssh_alias_editor.is_some()
            || [&self.address, &self.worker_address, &self.worker_code]
                .into_iter()
                .any(|field| !field.read(cx).value().is_empty())
    }

    /// Settings shows this page for the host it is open on.
    fn is_settings_host(&self) -> bool {
        self.settings_of
            .as_ref()
            .is_some_and(|id| *id == self.selected.as_ref().map(|host| host.id.clone()))
    }

    fn anchor(&self, field: SearchField) -> Option<ScrollAnchor> {
        self.search
            .as_ref()
            .filter(|(target, _)| *target == field)
            .map(|(_, anchor)| anchor.clone())
    }

    /// Open or close a row. Choices not read yet are read first.
    fn toggle(&mut self, row: Row, cx: &mut Context<Self>) {
        if self.open == Some(row) {
            self.open = None;
            cx.notify();
            return;
        }
        self.open = Some(row);
        match row {
            Row::Previews if self.file_preview.is_none() => self.change_file_preview(None, cx),
            Row::WorktreeHooks if self.worktree_hooks.is_none() => {
                self.change_worktree_hooks(None, cx)
            }
            Row::StartingMode if self.policy.is_none() => self.edit_policy(None, cx),
            Row::Push if self.push.is_none() => self.edit_push(None, cx),
            _ => cx.notify(),
        }
    }

    /// Read the values the closed rows show. A host that cannot say leaves
    /// its row without one, and opening the row says why.
    pub(crate) fn load_values(&mut self, cx: &mut Context<Self>) {
        if self.selected.is_none() && cx.global::<crate::app::ClientOnly>().0 {
            return;
        }
        let host = self.selected.clone();
        let generation = self.selection_gen;
        let task = cx.background_spawn(async move {
            let link = host.clone().map_or(
                crate::platform::HostLink::Local,
                crate::platform::HostLink::Remote,
            );
            (
                starting_mode(host.as_ref(), None).ok(),
                Self::push_service(host.as_ref(), None).ok(),
                link.workspace_preview_setting(None).ok(),
                link.worktree_hooks_setting(None).ok(),
            )
        });
        cx.spawn(async move |this, cx| {
            let (policy, push, preview, hooks) = task.await;
            let _ = this.update(cx, |s, cx| {
                // A choice made meanwhile is newer than what was read.
                if s.selection_gen != generation || s.busy {
                    return;
                }
                s.policy = s.policy.or(policy);
                if s.push.is_none() {
                    s.push = push;
                }
                if s.file_preview.is_none() {
                    s.file_preview = preview;
                }
                if s.worktree_hooks.is_none() {
                    s.worktree_hooks = hooks;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn remote_ssh_alias_controls(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let Some(host) = self.selected.as_ref() else {
            return div();
        };
        let host_id = host.id.clone();
        let host_name = host.name.clone();
        let saved = crate::app::ide::current(cx)
            .ssh_alias(&host_id)
            .map(str::to_owned);
        let editing_this = self
            .ssh_alias_editor
            .as_ref()
            .is_some_and(|(id, _, _)| id == &host_id);
        let action_label = if editing_this {
            "Close"
        } else if saved.is_some() {
            "Edit"
        } else {
            "Set"
        };
        let toggle_id = host_id.clone();
        let toggle_saved = saved.clone();
        let mut section = col()
            .min_w_0()
            .gap_1()
            .child(overview::setting(
                p,
                "host-remote-ssh-alias",
                SearchField::RemoteSshAlias.label(),
                action_label,
                !self.busy,
                cx.listener(move |s, _, w, cx| {
                    if s.ssh_alias_editor
                        .as_ref()
                        .is_some_and(|(id, _, _)| id == &toggle_id)
                    {
                        s.ssh_alias_editor = None;
                    } else {
                        let initial = toggle_saved.as_deref().unwrap_or("");
                        let input = field(initial, "devbox or ubuntu@10.0.0.5", false, w, cx);
                        s.ssh_alias_editor = Some((toggle_id.clone(), input, None));
                    }
                    cx.notify();
                }),
            ))
            .when_some(saved.as_ref().filter(|_| !editing_this), |sec, alias| {
                sec.child(kit::small(p, format!("SSH target · {alias}")))
            });
        if let Some((_, editor, error)) = self
            .ssh_alias_editor
            .as_ref()
            .filter(|(id, _, _)| id == &host_id)
        {
            let save_host_id = host_id.clone();
            let clear_host_id = host_id;
            section = section
                .child(kit::small(
                    p,
                    format!(
                        "SSH host alias used by Zed, VS Code, Cursor, and Neovim to open files on {host_name}."
                    ),
                ))
                .child(super::rail::form_input(editor, self.busy))
                .when_some(error.clone(), |sec, msg| {
                    sec.child(
                        div()
                            .text_size(p.text(Step::Meta))
                            .text_color(rgb(p.error))
                            .child(msg),
                    )
                })
                .child(
                    row()
                        .flex_wrap()
                        .gap_2()
                        .child(button(
                            p,
                            "save-remote-ssh-alias",
                            "Save",
                            false,
                            !self.busy,
                            cx.listener(move |s, _, _, cx| {
                                let Some((_, input, _)) = s
                                    .ssh_alias_editor
                                    .as_ref()
                                    .filter(|(id, _, _)| id == &save_host_id)
                                else {
                                    return;
                                };
                                let typed = input.read(cx).value().trim().to_owned();
                                if !typed.is_empty()
                                    && let Err(msg) = crate::platform::ide::validate_ssh_host(&typed)
                                {
                                    if let Some((_, _, err_slot)) = &mut s.ssh_alias_editor {
                                        *err_slot = Some(msg.to_owned());
                                    }
                                    cx.notify();
                                    return;
                                }
                                let target_id = save_host_id.clone();
                                let write = crate::app::ide::change(cx, move |settings| {
                                    let _ = settings.set_ssh_alias(
                                        &target_id,
                                        (!typed.is_empty()).then_some(typed.as_str()),
                                    );
                                });
                                s.ssh_alias_editor = None;
                                s.notice = "Saved remote SSH alias.".into();
                                cx.spawn(async move |this, cx| {
                                    if let Err(err) = write.await {
                                        let _ = this.update(cx, |s, cx| {
                                            s.failed = true;
                                            s.notice = format!("Could not save SSH alias: {err}");
                                            cx.notify();
                                        });
                                    }
                                })
                                .detach();
                                cx.notify();
                            }),
                        ))
                        .when(saved.is_some(), |r| {
                            r.child(button(
                                p,
                                "clear-remote-ssh-alias",
                                "Clear",
                                false,
                                !self.busy,
                                cx.listener(move |s, _, _, cx| {
                                    let target_id = clear_host_id.clone();
                                    let write = crate::app::ide::change(cx, move |settings| {
                                        let _ = settings.set_ssh_alias(&target_id, None);
                                    });
                                    s.ssh_alias_editor = None;
                                    s.notice = "Cleared remote SSH alias.".into();
                                    cx.spawn(async move |_, _| {
                                        let _ = write.await;
                                    })
                                    .detach();
                                    cx.notify();
                                }),
                            ))
                        })
                        .child(button(
                            p,
                            "cancel-remote-ssh-alias",
                            "Cancel",
                            false,
                            !self.busy,
                            cx.listener(|s, _, _, cx| {
                                s.ssh_alias_editor = None;
                                cx.notify();
                            }),
                        )),
                );
        }
        section
    }

    fn file_preview_controls(&self, p: Palette, cx: &Context<Self>) -> Div {
        let open = self.open == Some(Row::Previews);
        let value = match self.file_preview {
            _ if open => "Close",
            Some(status) if status.configured => "Allowed",
            Some(_) => "Workspace only",
            None => "Manage",
        };
        let mut section = col().min_w_0().gap_1().child(overview::setting(
            p,
            "host-file-preview-settings",
            "Previews outside workspaces",
            value,
            !self.busy,
            cx.listener(|s, _, _, cx| s.toggle(Row::Previews, cx)),
        ));
        if let Some(status) = self.file_preview.filter(|_| open) {
            let owner = self
                .selected
                .as_ref()
                .map_or("this computer", |host| &host.name);
            let choices = [(false, "Workspace only"), (true, "Allow outside workspace")]
                .into_iter()
                .map(|(allow, label)| {
                    kit::choice_button(
                        p,
                        ("host-file-preview-option", usize::from(allow)),
                        label,
                        status.configured == allow,
                        !self.busy,
                        cx.listener(move |s, _, _, cx| s.change_file_preview(Some(allow), cx)),
                    )
                });
            section = section
                .child(kit::small(p, format!("Which files devices paired with {owner} can preview.")))
                .child(row().flex_wrap().gap_1().children(choices))
                .when(self.selected.is_some() && status.environment, |v| {
                    v.child(kit::small(p, "This host's environment also enables outside previews with OX_ALLOW_OUTSIDE_WORKSPACE_PREVIEW."))
                });
        }
        section
    }

    fn worktree_hooks_controls(&self, p: Palette, cx: &Context<Self>) -> Div {
        let open = self.open == Some(Row::WorktreeHooks);
        let value = match self.worktree_hooks {
            _ if open => "Close",
            Some(status) if status.configured => "Trust all",
            Some(_) => "Require SHA-256 approval",
            None => "Manage",
        };
        let mut section = col().min_w_0().gap_1().child(overview::setting(
            p,
            "host-worktree-hooks-settings",
            SearchField::WorktreeHooks.label(),
            value,
            !self.busy,
            cx.listener(|s, _, _, cx| s.toggle(Row::WorktreeHooks, cx)),
        ));
        if let Some(status) = self.worktree_hooks.filter(|_| open) {
            let owner = self
                .selected
                .as_ref()
                .map_or("this computer", |host| &host.name);
            let choices = [
                (false, "Require SHA-256 approval"),
                (true, "Trust repository hooks"),
            ]
            .into_iter()
            .map(|(trust, label)| {
                kit::choice_button(
                    p,
                    ("host-worktree-hooks-option", usize::from(trust)),
                    label,
                    status.configured == trust,
                    !self.busy,
                    cx.listener(move |s, _, _, cx| s.change_worktree_hooks(Some(trust), cx)),
                )
            });
            section = section
                .child(kit::small(
                    p,
                    format!(
                        "Whether {owner} runs repository worktree setup/cleanup scripts without per-digest SHA-256 approval."
                    ),
                ))
                .child(row().flex_wrap().gap_1().children(choices))
                .when(self.selected.is_some() && status.environment, |v| {
                    v.child(kit::small(
                        p,
                        "This host's environment also trusts worktree hooks with OX_TRUST_REPO_WORKTREE_HOOKS.",
                    ))
                });
        }
        section
    }

    fn fetch_host_service(
        host: Option<&SavedHost>,
        enabled: Option<bool>,
    ) -> io::Result<HostServiceStatus> {
        match host {
            Some(host) => {
                let reply = host
                    .settings(ox_host_web::host_service::request(enabled))
                    .map_err(|err| {
                        if matches!(
                            err.kind(),
                            io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
                        ) {
                            io::Error::other(
                                "Update OX on this host to manage its background login service.",
                            )
                        } else {
                            err
                        }
                    })?;
                serde_json::from_value(reply).map_err(|_| {
                    io::Error::other(
                        "Update OX on this host to manage its background login service.",
                    )
                })
            }
            None => {
                let paths = ox_host_service::Paths::discover()?;
                // Route writes through the running ox-host daemon when available so
                // Desktop Hosts, Desktop Remote, and Mobile all write the same unit
                // using the host daemon's own binary path and environment.
                if enabled.is_some() && ox_host_service::is_running(&paths).unwrap_or(false) {
                    return ox_host_web::admin::request(
                        &paths.state_dir,
                        &ox_host_web::admin::Request::HostService { enabled },
                    )?
                    .host_service
                    .ok_or_else(|| {
                        io::Error::other(
                            "Update this host to manage its background login service here.",
                        )
                    });
                }
                let status = ox_host_web::host_service::apply(&paths, enabled)?;
                if status.stopping {
                    ox_host_web::host_service::schedule_service_stop(paths.state_dir);
                }
                Ok(status)
            }
        }
    }
    fn edit_host_service(&mut self, enabled: Option<bool>, cx: &mut Context<Self>) {
        let host = self.selected.clone();
        let selection_gen = self.selection_gen;
        self.work(
            cx,
            move || Self::fetch_host_service(host.as_ref(), enabled),
            move |s, service, _| {
                if s.selection_gen != selection_gen {
                    return;
                }
                let stopping = service.stopping;
                s.host_service = Some(service);
                if let Some(enabled) = enabled {
                    s.notice = if enabled {
                        "Background host enabled. It will start automatically at login.".into()
                    } else if stopping {
                        "Background host disabled and login service stopping. OX Desktop will start a local on-demand host as needed."
                            .into()
                    } else {
                        "Background host disabled. It will start on demand when OX Desktop opens."
                            .into()
                    };
                }
            },
        );
    }
    fn load_host_overview(&mut self, cx: &mut Context<Self>) {
        let host = self.selected.clone();
        let selection_gen = self.selection_gen;
        self.work(
            cx,
            move || {
                // Check update status first so an unreachable remote host fails
                // after a single timeout instead of two back-to-back timeouts.
                let status = update_command(host.as_ref(), Command::Status)?;
                let service = match host.as_ref() {
                    Some(host) => Self::fetch_host_service(Some(host), None).ok(),
                    None => Some(ox_host_web::host_service::status_for_reply()),
                };
                Ok((status, service))
            },
            move |s, (status, service), cx| {
                if s.selection_gen != selection_gen {
                    return;
                }
                s.status = Some(status);
                s.host_service = service;
                s.load_values(cx);
            },
        );
    }
    fn update(&mut self, command: Command, cx: &mut Context<Self>) {
        let host = self.selected.clone();
        self.work(
            cx,
            move || update_command(host.as_ref(), command),
            |s, status, _| s.status = Some(status),
        )
    }
    fn edit_policy(&mut self, set: Option<HostPolicy>, cx: &mut Context<Self>) {
        let host = self.selected.clone();
        self.work(
            cx,
            move || starting_mode(host.as_ref(), set),
            |s, policy, _| s.policy = Some(policy),
        );
    }
    /// Whether the host sends push alerts to paired phones, and through
    /// which service: read it, or change it from what was last read.
    fn push_service(
        host: Option<&SavedHost>,
        edit: Option<push_service::Edit>,
    ) -> io::Result<PushService> {
        match host {
            Some(h) => serde_json::from_value(
                h.settings(serde_json::json!({"action":"push_service","edit":edit}))?,
            )
            .map_err(|_| io::Error::other("Update the host to manage its push alerts.")),
            None => {
                let paths = ox_host_service::Paths::discover()?;
                ox_host_web::access::status(&paths).map_err(io::Error::other)?;
                ox_host_web::admin::request(
                    &paths.state_dir,
                    &ox_host_web::admin::Request::PushService { edit },
                )?
                .push_service
                .ok_or_else(|| io::Error::other("Update this host to manage its push alerts."))
            }
        }
    }
    fn edit_push(&mut self, after: Option<PushService>, cx: &mut Context<Self>) {
        let host = self.selected.clone();
        let edit = match (self.push.clone(), after) {
            (Some(before), Some(after)) => Some(push_service::Edit { before, after }),
            _ => None,
        };
        self.work(
            cx,
            move || Self::push_service(host.as_ref(), edit),
            |s, push, _| s.push = Some(push),
        );
    }
    fn profile(host: Option<SavedHost>, edit: Option<Edit>) -> io::Result<HostProfile> {
        match host {
            Some(h) => Ok(serde_json::from_value(h.settings(
                serde_json::json!({"action":"host_profile","edit":edit}),
            )?)?),
            None => {
                let paths = ox_host_service::Paths::discover()?;
                ox_host_web::access::status(&paths).map_err(io::Error::other)?;
                ox_host_web::admin::request(
                    &paths.state_dir,
                    &ox_host_web::admin::Request::HostProfile { edit },
                )?
                .profile
                .ok_or_else(|| io::Error::other("Update this host to edit its details."))
            }
        }
    }
    fn edit_profile(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let host = self.selected.clone();
        let task = cx.background_spawn(async move { Self::profile(host, None) });
        self.busy = true;
        self.failed = false;
        self.notice.clear();
        cx.notify();
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.busy = false;
                match result {
                    Ok(p) => {
                        let name =
                            field(&p.name, "Host name (defaults to system name)", false, w, cx);
                        let labels = field(
                            &p.labels.join(", "),
                            "Labels, separated by commas",
                            false,
                            w,
                            cx,
                        );
                        s.profile_fields = Some((p, name, labels));
                    }
                    Err(e) => s.notice = e.to_string(),
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn save_profile(&mut self, cx: &mut Context<Self>) {
        let Some((before, name, labels)) = &self.profile_fields else {
            return;
        };
        let after = HostProfile {
            name: name.read(cx).value().to_string(),
            labels: labels
                .read(cx)
                .value()
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
        }
        .normalized();
        let after = match after {
            Ok(after) => after,
            Err(e) => {
                self.notice = e.to_string();
                cx.notify();
                return;
            }
        };
        let edit = Edit {
            before: before.clone(),
            after,
        };
        let host = self.selected.clone();
        self.work(
            cx,
            move || Self::profile(host, Some(edit)),
            |s, _, _| {
                s.profile_fields = None;
                s.notice = "Host details saved.".into();
            },
        );
    }
    fn remove(&mut self, host: SavedHost, revoke: bool, cx: &mut Context<Self>) {
        self.work(
            cx,
            move || {
                if revoke {
                    host.revoke()?;
                } else {
                    host.forget()?;
                }
                hosts::list()
            },
            move |s, rows, cx| {
                s.hosts = rows;
                s.selected = None;
                s.links = None;
                s.host_use_editor = None;
                s.project_check_editor = None;
                s.policy = None;
                s.push = None;
                s.profile_fields = None;
                s.selection_gen = s.selection_gen.wrapping_add(1);
                s.host_service = (!cx.global::<crate::app::ClientOnly>().0)
                    .then(ox_host_web::host_service::status_for_reply);
                s.review = None;
                s.status = None;
                s.open = None;
                s.file_preview = None;
                cx.set_global(HostDirectory::new(s.hosts.clone()));
                s.notice = if revoke {
                    "This desktop has been revoked."
                } else {
                    "Host forgotten on this desktop."
                }
                .into();
            },
        );
    }
    fn add(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let entry = add::Entry::parse(&self.address.read(cx).value());
        // An address with no code and no invitation fragment means the other
        // machine is waiting in a pairing window, so nothing is redeemed.
        if entry.is_window() {
            let paired = move || {
                hosts::pair_window(&entry.address, &hosts::desktop_pairing_label())
                    .map(|h| (h, None))
            };
            return self.pair(w, cx, paired, true);
        }
        let link_workers = self.link_workers && !cx.global::<crate::app::ClientOnly>().0;
        let paired = move || {
            add::add(
                link_workers,
                || {
                    hosts::pair_invitation(
                        &entry.address,
                        &entry.code,
                        &hosts::desktop_pairing_label(),
                    )
                },
                || worker_links::link_this_computer(entry.address.clone(), entry.code.clone()),
            )
        };
        self.pair(w, cx, paired, true);
    }
    fn pair(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
        paired: impl FnOnce() -> io::Result<(SavedHost, Option<String>)> + Send + 'static,
        clear_fields: bool,
    ) {
        if self.busy {
            return;
        }
        let choice = self.pair_policy;
        let task = cx.background_spawn(async move {
            let (host, notice) = paired()?;
            let policy = choice
                .map(|selected| starting_mode(Some(&host), Some(selected)))
                .transpose();
            Ok::<_, io::Error>((host, notice, policy))
        });
        self.busy = true;
        self.notice.clear();
        cx.notify();
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.busy = false;
                match result {
                    Ok((host, notice, policy)) => {
                        s.pairing = false;
                        s.pair_policy = None;
                        s.choosing_pair_policy = false;
                        if clear_fields {
                            s.address.update(cx, |v, cx| v.set_value("", w, cx));
                        }
                        s.hosts
                            .retain(|h| h.id != host.id && h.origin != host.origin);
                        s.hosts.push(host.clone());
                        cx.set_global(HostDirectory::new(s.hosts.clone()));
                        s.select(Some(host), cx);
                        let mut notes = vec![format!(
                            "PLAYER 2 HAS JOINED · Paired with {}.",
                            s.selected
                                .as_ref()
                                .map_or("host", |host| host.name.as_str())
                        )];
                        notes.extend(notice);
                        match policy {
                            Ok(current) => s.policy = current,
                            Err(error) => {
                                s.failed = true;
                                notes.push(format!("Could not change its mode policy: {error}"));
                            }
                        }
                        s.notice = notes.join(" ");
                    }
                    Err(e) => {
                        s.failed = true;
                        s.notice = format!("Could not pair host: {e}");
                    }
                }
                cx.notify()
            });
        })
        .detach()
    }
}
/// The mode a host starts sessions in: read it, or set it.
pub(super) fn starting_mode(
    host: Option<&SavedHost>,
    set: Option<HostPolicy>,
) -> io::Result<HostPolicy> {
    if let Some(h) = host {
        let response = h.settings(serde_json::json!({"action":"host_mode_policy","set":set}))?;
        serde_json::from_value(response["policy"].clone())
            .map_err(|_| io::Error::other("Update the host to manage its mode policy."))
    } else {
        let paths = ox_host_service::Paths::discover()?;
        if let Some(policy) = set {
            policy.save(&paths.state_dir)?;
            return Ok(policy);
        }
        HostPolicy::read(&paths.state_dir)
    }
}

/// Ask a host about its updates, or change how it installs them.
pub(crate) fn update_command(host: Option<&SavedHost>, command: Command) -> io::Result<Status> {
    if let Some(host) = host {
        return host.updates(command);
    }
    let paths = ox_host_service::Paths::discover()?;
    ox_host_web::access::status(&paths).map_err(io::Error::other)?;
    ox_host_web::admin::request(
        &paths.state_dir,
        &ox_host_web::admin::Request::Update { command },
    )?
    .update
    .ok_or_else(|| io::Error::other("The host needs an update to manage its settings here"))
}

/// How a host with a package store installs updates, and from where. `mode`
/// is the one in force, which can differ from the stored one.
pub(super) fn update_controls<V: 'static>(
    p: Palette,
    status: &Status,
    mode: Mode,
    enabled: bool,
    run: impl Fn(&mut V, Command, &mut Context<V>) + Copy + 'static,
    cx: &Context<V>,
) -> Div {
    let choice = |label: &'static str, selected: bool, command: Command| {
        kit::choice_button(
            p,
            label,
            label,
            selected,
            enabled,
            cx.listener(move |s, _, _, cx| run(s, command, cx)),
        )
    };
    let action = |id: &'static str, label: &'static str, command: Command| {
        button(
            p,
            id,
            label,
            false,
            enabled,
            cx.listener(move |s, _, _, cx| run(s, command, cx)),
        )
    };
    let set_mode = |mode| Command::SetMode { mode };
    let set_channel = |channel| Command::SetChannel { channel };
    col()
        .gap(px(kit::SPACE_S))
        .child(super::layout::field(
            p,
            "Install updates",
            row()
                .flex_wrap()
                .gap_1()
                .child(choice(
                    "Automatic when idle",
                    mode == Mode::Automatic,
                    set_mode(Mode::Automatic),
                ))
                .child(choice(
                    "Download only",
                    mode == Mode::Download,
                    set_mode(Mode::Download),
                ))
                .child(choice(
                    "Manual",
                    mode == Mode::Manual,
                    set_mode(Mode::Manual),
                )),
        ))
        .child(super::layout::field(
            p,
            "Channel",
            row()
                .flex_wrap()
                .gap_1()
                .child(choice(
                    "Stable",
                    status.channel == Channel::Stable,
                    set_channel(Channel::Stable),
                ))
                .child(choice(
                    "Dev",
                    status.channel == Channel::Dev,
                    set_channel(Channel::Dev),
                )),
        ))
        .child(
            row()
                .flex_wrap()
                .gap(px(kit::SPACE_S))
                .child(action("host-update-now", "Update now", Command::UpdateNow))
                .child(if status.scheduled {
                    action(
                        "cancel-host-update",
                        "Cancel scheduled update",
                        Command::Cancel,
                    )
                } else {
                    action(
                        "host-update-idle",
                        "Update when idle",
                        Command::UpdateWhenIdle,
                    )
                })
                .child(action("host-update-refresh", "Refresh", Command::Status)),
        )
}

/// Background host (start at login) editor for the inspected host.
fn login_service_control<F>(
    p: Palette,
    id_prefix: &'static str,
    service: &HostServiceStatus,
    busy: bool,
    mut on_toggle: impl FnMut(bool) -> F,
) -> Div
where
    F: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
{
    let installed = service.installed;
    let can_toggle = !busy && service.managed;
    let mut row = row().w_full().flex_wrap().gap(px(kit::SPACE_S)).child(
        col()
            .flex_1()
            .min_w(px(150.))
            .max_w_full()
            .child(
                div()
                    .text_size(p.text(Step::Ui))
                    .text_color(rgb(p.fg))
                    .child(SearchField::Startup.label()),
            )
            .child(kit::small(p, service.summary())),
    );
    if !service.managed {
        row = row.child(kit::small(p, "User-managed"));
    }
    if service.managed {
        for (index, (label, target)) in [("On", true), ("Off", false)].into_iter().enumerate() {
            let click = on_toggle(target);
            row = row.child(crate::kit::choice_button(
                p,
                (id_prefix, index),
                label,
                installed == target,
                can_toggle,
                move |event, window, cx| {
                    if installed != target {
                        click(event, window, cx);
                    }
                },
            ));
        }
    }
    row.p(px(kit::SPACE_S))
}

/// The paired hosts this desktop can open. Pairings made through Tailscale
/// are left out: only Settings → Hosts lists them, to be removed.
#[derive(Default)]
pub(crate) struct HostDirectory(pub Vec<SavedHost>);
impl Global for HostDirectory {}
impl HostDirectory {
    pub(crate) fn new(mut hosts: Vec<SavedHost>) -> Self {
        hosts.retain(|host| !host.is_legacy_tailscale());
        Self(hosts)
    }
}
/// Save the name a paired host reported on connect, so a rename there
/// reaches every list on this desktop.
pub(crate) fn host_renamed(host: &SavedHost, name: &str, cx: &mut App) {
    let name = name.trim();
    let directory = cx.global::<HostDirectory>();
    if name.is_empty()
        || !directory
            .0
            .iter()
            .any(|h| h.same_pairing(host) && h.name != name)
    {
        return;
    }
    let mut rows = directory.0.clone();
    for row in rows.iter_mut().filter(|h| h.same_pairing(host)) {
        row.name = name.to_owned();
    }
    cx.set_global(HostDirectory(rows));
    let host = host.clone();
    let name = name.to_owned();
    cx.background_spawn(async move {
        let _ = host.save_name(&name);
    })
    .detach();
}
impl Hosts {
    /// How sessions start on the shown host. Settings has a page for its own
    /// host, where each agent's mode is chosen too.
    fn starting_mode_controls(&self, p: Palette, cx: &Context<Self>) -> Div {
        const TITLE: &str = "Starting mode for new sessions";
        let value = self.policy.map(HostPolicy::choice_label);
        if self.is_settings_host() {
            return div().child(overview::setting(
                p,
                "edit-host-mode",
                TITLE,
                value.unwrap_or("New threads"),
                true,
                cx.listener(|_, _, _, cx| cx.emit(OpenSetting(SearchField::StartingMode))),
            ));
        }
        let open = self.open == Some(Row::StartingMode);
        let section = col().gap_1().child(overview::setting(
            p,
            "edit-host-mode",
            TITLE,
            if open {
                "Close"
            } else {
                value.unwrap_or("Configure")
            },
            !self.busy,
            cx.listener(|s, _, _, cx| s.toggle(Row::StartingMode, cx)),
        ));
        let Some(current) = self.policy.filter(|_| open) else {
            return section;
        };
        let choices = HostPolicy::ALL
            .into_iter()
            .enumerate()
            .map(|(index, mode)| {
                kit::choice_button(
                    p,
                    ("host-mode", index),
                    mode.choice_label(),
                    current == mode,
                    !self.busy,
                    cx.listener(move |s, _, _, cx| s.edit_policy(Some(mode), cx)),
                )
            });
        section
            .child(row().flex_wrap().gap_1().children(choices))
            .child(kit::small(p, current.precedence()))
    }

    /// Whether the shown host alerts paired phones, and through which service.
    fn push_controls(&self, p: Palette, cx: &Context<Self>) -> Div {
        let open = self.open == Some(Row::Push);
        let value = match &self.push {
            _ if open => "Close",
            Some(push) if push.enabled => "On",
            Some(_) => "Off",
            None => "Configure",
        };
        let section = col().gap_1().child(overview::setting(
            p,
            "edit-host-push",
            SearchField::PushAlerts.label(),
            value,
            !self.busy,
            cx.listener(|s, _, _, cx| s.toggle(Row::Push, cx)),
        ));
        let Some(current) = self.push.clone().filter(|_| open) else {
            return section;
        };
        let mut choices = row().flex_wrap().gap_1();
        for (index, (label, enabled)) in [("On", true), ("Off", false)].into_iter().enumerate() {
            let after = PushService {
                enabled,
                ..current.clone()
            };
            choices = choices.child(kit::choice_button(
                p,
                ("host-push", index),
                label,
                current.enabled == enabled,
                !self.busy,
                cx.listener(move |s, _, _, cx| s.edit_push(Some(after.clone()), cx)),
            ));
        }
        if current.origin != push_service::DEFAULT_ORIGIN {
            let after = PushService {
                origin: push_service::DEFAULT_ORIGIN.into(),
                credential: false,
                ..current.clone()
            };
            choices = choices.child(button(
                p,
                "host-push-built-in",
                "Use the built-in service",
                false,
                !self.busy,
                cx.listener(move |s, _, _, cx| s.edit_push(Some(after.clone()), cx)),
            ));
        }
        section.child(choices).child(kit::small(
            p,
            format!(
                "Service: {}{}",
                current.origin,
                if current.credential {
                    " (relay with a host credential)"
                } else if push_service::is_built_in_origin(&current.origin) {
                    " (built in)"
                } else {
                    ""
                }
            ),
        ))
    }
}
impl Render for Hosts {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::get(cx);
        let local = !cx.global::<crate::app::ClientOnly>().0;
        let machines = self.hosts.len() + usize::from(local);
        let header = row()
            .min_w_0()
            .flex_wrap()
            .gap(px(kit::SPACE_S))
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .when(self.settings_of.is_none(), |title| {
                        title.child(super::layout::heading(p, "Hosts"))
                    })
                    .child(kit::small(
                        p,
                        match (local, self.hosts.len()) {
                            (true, 0) => "Local host".to_owned(),
                            (true, n) => format!("1 local · {n} paired"),
                            (false, 1) => "1 paired host".to_owned(),
                            (false, n) => format!("{n} paired hosts"),
                        },
                    )),
            )
            .when(!self.pairing, |bar| {
                bar.child(button(
                    p,
                    "show-pair-host",
                    "Pair a host",
                    self.review.is_none(),
                    !self.busy,
                    cx.listener(|s, _, window, cx| {
                        s.pairing = true;
                        let field = s.address.clone();
                        window.on_next_frame(move |window, cx| {
                            field.read(cx).focus_handle(cx).focus(window, cx)
                        });
                        cx.notify();
                    }),
                ))
            });
        let mut roster = kit::inline_sheet(p, "host-directory");
        // This computer, then the paired hosts as saved, unless the operator
        // chose an order (Appearance & input → All hosts overview).
        let listed: Vec<(Option<String>, Option<SavedHost>)> = local
            .then_some((None, None))
            .into_iter()
            .chain(
                self.hosts
                    .iter()
                    .map(|host| (Some(host.id.clone()), Some(host.clone()))),
            )
            .collect();
        for (_, host) in crate::app::overview::ordered(cx, listed, |(id, _)| id) {
            let Some(host) = host else {
                roster = roster.child(
                    overview::MachineRow {
                        name: "This computer".into(),
                        detail: format!(
                            "Local · {} · {}",
                            std::env::consts::OS,
                            std::env::consts::ARCH
                        ),
                        icon: gpui_component::IconName::SquareTerminal,
                    }
                    .button(
                        p,
                        "local-host",
                        self.selected.is_none(),
                        !self.busy,
                        cx.listener(|s, _, _, cx| s.select(None, cx)),
                    ),
                );
                continue;
            };
            let address = ox_host_web::short_address(&host.origin);
            // While this desktop is connected to the host: whether the
            // traffic goes directly or through a relay, and how fast.
            let address = match ox_host_web::iroh_link::reach(&host.origin) {
                Some(reach) => format!("{address} · {}", reach.short()),
                None => address,
            };
            let origin = host.origin.clone();
            if host.is_legacy_tailscale() {
                // An old pairing cannot be opened; it can only be removed.
                roster = roster.child(
                    col()
                        .p(px(kit::SPACE_S))
                        .gap_1()
                        .child(host.name.clone())
                        .child(
                            div()
                                .text_size(p.text(Step::Label))
                                .text_color(rgb(p.warning))
                                .child(ox_host_web::LEGACY_TAILSCALE_HELP),
                        )
                        .child(button(
                            p,
                            format!("remove-legacy-host-{}", host.id),
                            "Remove",
                            false,
                            !self.busy,
                            cx.listener(move |s, _, _, cx| s.remove(host.clone(), false, cx)),
                        )),
                );
                continue;
            }
            roster = roster.child(
                overview::MachineRow {
                    name: host.name.clone().into(),
                    detail: address,
                    icon: gpui_component::IconName::Globe,
                }
                .button(
                    p,
                    format!("host-{}", host.id),
                    self.selected.as_ref().is_some_and(|h| h.id == host.id),
                    !self.busy,
                    cx.listener(move |s, _, _, cx| s.select(Some(host.clone()), cx)),
                )
                .tooltip(origin),
            );
        }
        let mut list = col().min_w_0().gap(px(kit::SPACE_XS));
        if self.selected.is_some() || local {
            let name = self
                .selected
                .as_ref()
                .map_or("This computer", |host| host.name.as_str());
            list = list.child(
                col()
                    .gap(px(kit::SPACE_XS))
                    .py(px(kit::SPACE_S))
                    .child(kit::micro_label(p, "HOST SETTINGS"))
                    .child(super::layout::heading(p, name.to_owned())),
            );
            list = list.child(super::layout::section(p, "Identity"));
        }
        if let Some(host) = &self.selected {
            let origin = host.origin.clone();
            list = list.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .font_family(crate::appearance::LABEL_FONT)
                            .text_size(p.text(Step::Meta))
                            .text_color(rgb(p.muted))
                            .child(host.origin.clone()),
                    )
                    .child(button(
                        p,
                        "copy-host-address",
                        "Copy address",
                        false,
                        true,
                        move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(origin.clone()))
                        },
                    )),
            );
        }
        let managed = self.selected.is_some() || local;
        if managed {
            if let Some((_, name, labels)) = &self.profile_fields {
                list = list
                    .child(super::layout::field(
                        p,
                        "Host name",
                        super::rail::form_input(name, self.busy),
                    ))
                    .child(super::layout::field(
                        p,
                        "Labels",
                        super::rail::form_input(labels, self.busy),
                    ))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(button(
                                p,
                                "save-host-details",
                                "Save",
                                false,
                                !self.busy,
                                cx.listener(|s, _, _, cx| s.save_profile(cx)),
                            ))
                            .child(button(
                                p,
                                "cancel-host-details",
                                "Cancel",
                                false,
                                !self.busy,
                                cx.listener(|s, _, _, cx| {
                                    s.profile_fields = None;
                                    cx.notify();
                                }),
                            )),
                    );
            } else {
                list = list.child(super::layout::search_target(
                    p,
                    self.anchor(SearchField::HostName),
                    div().child(overview::setting(
                        p,
                        "edit-host-details",
                        SearchField::HostName.label(),
                        "Edit",
                        !self.busy,
                        cx.listener(|s, _, w, cx| s.edit_profile(w, cx)),
                    )),
                ));
            }
            list = list
                .child(super::layout::section(p, "Agents"))
                .child(self.starting_mode_controls(p, cx))
                .child(super::layout::search_target(
                    p,
                    self.anchor(SearchField::WorkerLinks),
                    self.worker_controls(p, cx),
                ))
                .child(super::layout::section(p, "Access"));
            let service = if let Some(service) = self.host_service.clone() {
                login_service_control(p, "host-login-service", &service, self.busy, |target| {
                    cx.listener(move |s, _, _, cx| s.edit_host_service(Some(target), cx))
                })
            } else {
                div().child(overview::setting(
                    p,
                    "check-host-login-service",
                    "Background host at login",
                    "Configure",
                    !self.busy,
                    cx.listener(|s, _, _, cx| s.edit_host_service(None, cx)),
                ))
            };
            list = list
                .child(super::layout::search_target(
                    p,
                    self.anchor(SearchField::Startup),
                    service,
                ))
                .child(super::layout::search_target(
                    p,
                    self.anchor(SearchField::FilePreviews),
                    self.file_preview_controls(p, cx),
                ))
                .child(super::layout::search_target(
                    p,
                    self.anchor(SearchField::WorktreeHooks),
                    self.worktree_hooks_controls(p, cx),
                ))
                .when(self.selected.is_some(), |list| {
                    list.child(super::layout::search_target(
                        p,
                        self.anchor(SearchField::RemoteSshAlias),
                        self.remote_ssh_alias_controls(p, cx),
                    ))
                })
                .child(super::layout::search_target(
                    p,
                    self.anchor(SearchField::PushAlerts),
                    self.push_controls(p, cx),
                ));
        }
        if let Some(host) = self.selected.clone() {
            list = list.child(row().child(button(
                p,
                "review-keys",
                "Send API keys…",
                false,
                !self.busy,
                cx.listener(move |s, _, _, cx| {
                    let host = host.clone();
                    s.work(
                        cx,
                        move || {
                            KeyReview::prepare(
                                host,
                                crate::settings::load().map_err(io::Error::other)?,
                            )
                        },
                        |s, r, _| s.review = Some(r),
                    );
                }),
            )));
        }
        if let Some(review) = &self.review {
            list=list.child(div().text_color(rgb(p.warning)).child(format!("Send selected API keys to {} ({}). Anyone with access to that host’s OX key store can use the keys and incur charges. Revoking this desktop later leaves the copies on the host.",review.host.name,ox_host_web::short_address(&review.host.origin))));
            for (i, row) in review.rows.iter().enumerate() {
                let key = &row.key;
                let status = &row.status;
                let label = if key.scope == "https://api.search.brave.com/" {
                    format!("Brave Search ({})", key.name)
                } else {
                    key.name.clone()
                };
                list = list.child(button(
                    p,
                    ("transfer-key", i),
                    format!(
                        "{} {label} · {} · {status}",
                        if row.selected { "☑" } else { "☐" },
                        key.scope
                    ),
                    false,
                    !self.busy && row.available,
                    cx.listener(move |s, _, _, cx| {
                        if let Some(r) = &mut s.review {
                            r.rows[i].selected = !r.rows[i].selected;
                        }
                        cx.notify();
                    }),
                ));
            }
            let count = review.rows.iter().filter(|row| row.selected).count();
            if review.rows.is_empty() {
                list = list.child("This computer has no configured API keys to send.");
            }
            list = list.child(
                div()
                    .flex()
                    .gap_2()
                    .child(button(
                        p,
                        "send-keys",
                        format!("Send {count} selected"),
                        true,
                        count > 0 && !self.busy,
                        cx.listener(|s, _, _, cx| {
                            if let Some(r) = s.review.take() {
                                s.work(
                                    cx,
                                    move || {
                                        let host = r.host.name.clone();
                                        r.send(crate::settings::request)
                                            .map(|receipt| receipt.message(&host))
                                    },
                                    |s, message, _| s.notice = message,
                                );
                            }
                        }),
                    ))
                    .child(button(
                        p,
                        "cancel-keys",
                        "Cancel",
                        false,
                        !self.busy,
                        cx.listener(|s, _, _, cx| {
                            s.review = None;
                            cx.notify()
                        }),
                    )),
            );
        }
        if let Some(status) = &self.status {
            list = list
                .child(super::layout::section(p, "Updates"))
                .child(kit::small(
                    p,
                    format!("OX {} · {}", status.installed, status.message),
                ));
            if self.is_settings_host() {
                list = list.child(overview::setting(
                    p,
                    "open-host-updates",
                    "How this host updates",
                    "Updates & about",
                    true,
                    cx.listener(|_, _, _, cx| cx.emit(OpenSetting(SearchField::Updates))),
                ));
            } else if status.managed {
                list = list.child(update_controls(
                    p,
                    status,
                    status.mode,
                    !self.busy,
                    Self::update,
                    cx,
                ));
            }
        }
        if let Some(host) = self.selected.clone() {
            let revoke = host.clone();
            let forget = host;
            list = list
                .child(super::layout::section(p, "Remove this pairing"))
                .child(
                    row()
                        .flex_wrap()
                        .gap(px(kit::SPACE_S))
                        .child(kit::danger_button(
                            p,
                            "revoke-desktop",
                            "Revoke this desktop",
                            !self.busy,
                            cx.listener(move |s, _, _, cx| {
                                s.remove(revoke.clone(), true, cx);
                            }),
                        ))
                        .child(kit::danger_button(
                            p,
                            "forget-host",
                            "Forget on this desktop",
                            !self.busy,
                            cx.listener(move |s, _, _, cx| s.remove(forget.clone(), false, cx)),
                        )),
                );
        }
        let detail = list;
        let mut page = col().min_w_0().gap(px(kit::SPACE_M)).child(header);
        if self.busy {
            page = page.child(kit::small(p, "Contacting host…"));
        }
        if !self.notice.is_empty() {
            page = page.child(kit::banner_tone_dismiss(
                p,
                "host-management-result",
                "host-management-result-dismiss",
                if self.failed { p.error } else { p.success },
                self.notice.clone(),
                cx.listener(|s, _, _, cx| {
                    s.notice.clear();
                    s.failed = false;
                    cx.notify();
                }),
            ));
        }
        if machines != 0 {
            page = page.child(roster);
        }
        if machines > 1 && self.order_link.as_ref().is_none_or(|offered| offered(cx)) {
            page = page.child(row().child(kit::toolbar_button(
                p,
                "host-order",
                "Change the order in Appearance & input → All hosts overview",
                true,
                cx.listener(|_, _, _, cx| cx.emit(ShowHostOrder)),
            )));
        }
        if !self.pairing {
            return page.child(detail);
        }
        let mut list = kit::inline_sheet(p, "host-pairing-form").p(px(kit::SPACE_M)).gap(px(kit::SPACE_S))
            .child(super::layout::heading(p, "Pair a host"))
            .child(kit::small(p, "Run ox host pair on the other machine and paste its invitation here. You can also use its address during a pairing window."))
            .child(super::rail::form_input(&self.address, self.busy));
        let mut options = row().flex_wrap().gap(px(kit::SPACE_S));
        if !cx.global::<crate::app::ClientOnly>().0 {
            let entry = add::Entry::parse(&self.address.read(cx).value());
            let window = !entry.address.is_empty() && entry.is_window();
            let ticked = self.link_workers && !window;
            options = options.child(kit::toolbar_button(
                p,
                "add-host-workers",
                format!(
                    "{} Link this computer's host",
                    if ticked { "☑" } else { "☐" }
                ),
                !self.busy && !window,
                cx.listener(|s, _, _, cx| {
                    s.link_workers = !s.link_workers;
                    cx.notify();
                }),
            ));
            if window {
                list = list.child(
                    div()
                        .text_size(p.text(Step::Label))
                        .text_color(rgb(p.muted))
                        .child(format!("{}.", add::WORKER_HINT)),
                );
            }
        }
        options = options.child(kit::toolbar_button(
            p,
            "pair-mode",
            format!(
                "Starting mode · {}",
                self.pair_policy
                    .map_or("Use host setting", HostPolicy::choice_label)
            ),
            !self.busy,
            cx.listener(|s, _, _, cx| {
                s.choosing_pair_policy = !s.choosing_pair_policy;
                cx.notify();
            }),
        ));
        list = list.child(options);
        if self.choosing_pair_policy {
            let mut modes = div().flex().gap_2().flex_wrap();
            for (index, choice) in std::iter::once(None)
                .chain(HostPolicy::ALL.into_iter().map(Some))
                .enumerate()
            {
                modes = modes.child(crate::kit::choice_button(
                    p,
                    ("new-host-mode", index),
                    choice.map_or("Use host setting", HostPolicy::choice_label),
                    choice == self.pair_policy,
                    !self.busy,
                    cx.listener(move |s, _, _, cx| {
                        s.pair_policy = choice;
                        s.choosing_pair_policy = false;
                        cx.notify();
                    }),
                ));
            }
            list = list.child(modes);
        }
        list = list
            .child(kit::small(p, "For shell access or subscription sign-in, add --terminal to the command. Add --worker-host to allow worker jobs."))
            .child(row().flex_wrap().gap(px(kit::SPACE_S)).child(button(
                p, "add-host", "Pair host", self.review.is_none(), !self.busy,
                cx.listener(|s, _, w, cx| s.add(w, cx)),
            )).child(kit::toolbar_button(p, "cancel-pair-host", "Cancel", !self.busy,
                cx.listener(|s, _, w, cx| {
                    s.pairing = false;
                    // Cancelled, so there is no form left to come back to.
                    s.address.update(cx, |field, cx| field.set_value("", w, cx));
                    cx.notify();
                }))));
        page.child(list).child(detail)
    }
}
