mod add;
mod overview;
mod worker_links;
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

pub(crate) struct Hosts {
    links: Option<worker_links::Directory>,
    pub(super) search_startup: Option<ScrollAnchor>,
    worker_address: Entity<InputState>,
    worker_code: Entity<InputState>,
    host_use_editor: Option<(String, Entity<InputState>)>,
    project_check_editor: Option<(String, Vec<ox_host_web::devices::ProjectCheck>)>,
    address: Entity<InputState>,
    /// Also let this computer's host run workers on the host being added.
    link_workers: bool,
    profile_fields: Option<(HostProfile, Entity<InputState>, Entity<InputState>)>,
    hosts: Vec<SavedHost>,
    selected: Option<SavedHost>,
    policy: Option<HostPolicy>,
    file_preview: Option<ox_desk_core::settings_protocol::workspace_preview::Status>,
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
            search_startup: None,
            worker_address: field("", "Host invitation or host URL", false, w, cx),
            worker_code: field("", "Code (for a host URL)", true, w, cx),
            host_use_editor: None,
            project_check_editor: None,
            profile_fields: None,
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
        self.policy = None;
        self.file_preview = None;
        self.push = None;
        self.profile_fields = None;
        self.host_service = None;
        self.selection_gen = self.selection_gen.wrapping_add(1);
        self.status = None;
        self.review = None;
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

    fn file_preview_controls(&self, p: Palette, cx: &Context<Self>) -> Div {
        let mut section = col().min_w_0().gap_1().child(overview::setting(
            p,
            "host-file-preview-settings",
            "File previews",
            if self.file_preview.is_some() {
                "Close"
            } else {
                "Manage"
            },
            !self.busy,
            cx.listener(|s, _, _, cx| {
                if s.file_preview.take().is_some() {
                    cx.notify();
                } else {
                    s.change_file_preview(None, cx);
                }
            }),
        ));
        if let Some(status) = self.file_preview {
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
                .child(kit::small(p, format!("Saved file preview access for devices paired with {owner}.")))
                .child(row().flex_wrap().gap_1().children(choices))
                .when(self.selected.is_some() && status.environment, |v| {
                    v.child(kit::small(p, "This host's environment also enables outside previews with OX_ALLOW_OUTSIDE_WORKSPACE_PREVIEW."))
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
                let status = match host.as_ref() {
                    Some(host) => host.updates(Command::Status)?,
                    None => {
                        let paths = ox_host_service::Paths::discover()?;
                        ox_host_web::access::status(&paths).map_err(io::Error::other)?;
                        ox_host_web::admin::request(
                            &paths.state_dir,
                            &ox_host_web::admin::Request::Update {
                                command: Command::Status,
                            },
                        )?
                        .update
                        .ok_or_else(|| {
                            io::Error::other("The host needs an update to manage its settings here")
                        })?
                    }
                };
                let service = match host.as_ref() {
                    Some(host) => Self::fetch_host_service(Some(host), None).ok(),
                    None => Some(ox_host_web::host_service::status_for_reply()),
                };
                Ok((status, service))
            },
            move |s, (status, service), _| {
                if s.selection_gen != selection_gen {
                    return;
                }
                s.status = Some(status);
                s.host_service = service;
            },
        );
    }
    fn update(&mut self, command: Command, cx: &mut Context<Self>) {
        let host = self.selected.clone();
        self.work(
            cx,
            move || match host {
                Some(host) => host.updates(command),
                None => {
                    let paths = ox_host_service::Paths::discover()?;
                    ox_host_web::access::status(&paths).map_err(io::Error::other)?;
                    ox_host_web::admin::request(
                        &paths.state_dir,
                        &ox_host_web::admin::Request::Update { command },
                    )?
                    .update
                    .ok_or_else(|| {
                        io::Error::other("The host needs an update to manage its settings here")
                    })
                }
            },
            |s, status, _| s.status = Some(status),
        )
    }
    fn host_policy(host: Option<&SavedHost>, set: Option<HostPolicy>) -> io::Result<HostPolicy> {
        if let Some(h) = host {
            let response =
                h.settings(serde_json::json!({"action":"host_mode_policy","set":set}))?;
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
    fn edit_policy(&mut self, set: Option<HostPolicy>, cx: &mut Context<Self>) {
        let host = self.selected.clone();
        self.work(
            cx,
            move || Self::host_policy(host.as_ref(), set),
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
                .map(|selected| Self::host_policy(Some(&host), Some(selected)))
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
                    .child("Start background host at login"),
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
                    .child(super::layout::heading(p, "Hosts"))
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
            list = list
                .child(self.worker_controls(p, cx))
                .child(self.file_preview_controls(p, cx));
        }
        if let Some(host) = self.selected.clone() {
            let revoke = host.clone();
            let forget = host.clone();
            let origin = host.origin.clone();
            list = list
                .child(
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
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(button(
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
                        ))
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
        if self.selected.is_some() || !cx.global::<crate::app::ClientOnly>().0 {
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
                list = list.child(overview::setting(
                    p,
                    "edit-host-details",
                    "Host name and labels",
                    "Edit",
                    !self.busy,
                    cx.listener(|s, _, w, cx| s.edit_profile(w, cx)),
                ));
            }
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
        if self.selected.is_some() || !cx.global::<crate::app::ClientOnly>().0 {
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
            list = list.child(super::layout::search_target(
                p,
                self.search_startup.clone(),
                service,
            ));
        }
        if self.selected.is_some() || !cx.global::<crate::app::ClientOnly>().0 {
            if let Some(current) = self.policy {
                let mut choices = div().flex().gap_2().flex_wrap();
                for (index, mode) in HostPolicy::ALL.into_iter().enumerate() {
                    choices = choices.child(crate::kit::choice_button(
                        p,
                        ("host-mode", index),
                        mode.label(),
                        current == mode,
                        !self.busy,
                        cx.listener(move |s, _, _, cx| s.edit_policy(Some(mode), cx)),
                    ));
                }
                list = list
                    .child("Default starting mode")
                    .child(
                        div()
                            .text_size(p.text(Step::Meta))
                            .text_color(rgb(p.muted))
                            .child("Default mode for new sessions on this host. You can still choose any mode per session."),
                    )
                    .child(choices);
            } else {
                list = list.child(overview::setting(
                    p,
                    "edit-host-mode",
                    "Default starting mode",
                    "Configure",
                    !self.busy,
                    cx.listener(|s, _, _, cx| s.edit_policy(None, cx)),
                ));
            }
        }
        if self.selected.is_some() || !cx.global::<crate::app::ClientOnly>().0 {
            if let Some(current) = self.push.clone() {
                let mut choices = div().flex().gap_2().flex_wrap();
                for (index, (label, enabled)) in
                    [("On", true), ("Off", false)].into_iter().enumerate()
                {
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
                list = list
                    .child("Push alerts to paired phones")
                    .child(choices)
                    .child(format!(
                        "Service: {}{}",
                        current.origin,
                        if current.credential {
                            " (relay with a host credential)"
                        } else if push_service::is_built_in_origin(&current.origin) {
                            " (built in)"
                        } else {
                            ""
                        }
                    ));
            } else {
                list = list.child(overview::setting(
                    p,
                    "edit-host-push",
                    "Phone push alerts",
                    "Configure",
                    !self.busy,
                    cx.listener(|s, _, _, cx| s.edit_push(None, cx)),
                ));
            }
        }
        if let Some(status) = &self.status {
            list = list.child(format!("OX {} · {}", status.installed, status.message));
            if status.managed {
                let mut controls = div().flex().gap_2().flex_wrap();
                for (label, command, selected) in [
                    (
                        "Automatic when idle",
                        Command::SetMode {
                            mode: Mode::Automatic,
                        },
                        status.mode == Mode::Automatic,
                    ),
                    (
                        "Download only",
                        Command::SetMode {
                            mode: Mode::Download,
                        },
                        status.mode == Mode::Download,
                    ),
                    (
                        "Manual",
                        Command::SetMode { mode: Mode::Manual },
                        status.mode == Mode::Manual,
                    ),
                    (
                        "Stable",
                        Command::SetChannel {
                            channel: Channel::Stable,
                        },
                        status.channel == Channel::Stable,
                    ),
                    (
                        "Dev",
                        Command::SetChannel {
                            channel: Channel::Dev,
                        },
                        status.channel == Channel::Dev,
                    ),
                    ("Update now", Command::UpdateNow, false),
                    ("Update when idle", Command::UpdateWhenIdle, false),
                    ("Refresh", Command::Status, false),
                ] {
                    controls = controls.child(kit::choice_button(
                        p,
                        label,
                        label,
                        selected,
                        !self.busy,
                        cx.listener(move |s, _, _, cx| s.update(command, cx)),
                    ));
                }
                if status.scheduled {
                    controls = controls.child(button(
                        p,
                        "cancel-host-update",
                        "Cancel scheduled update",
                        false,
                        !self.busy,
                        cx.listener(|s, _, _, cx| s.update(Command::Cancel, cx)),
                    ));
                }
                list = list.child(controls);
            }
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
                "Mode policy · {}",
                self.pair_policy
                    .map_or("Use host setting", HostPolicy::label)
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
                    choice.map_or("Use host setting", HostPolicy::label),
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
                cx.listener(|s, _, _, cx| {
                    s.pairing = false;
                    cx.notify();
                }))));
        page.child(list).child(detail)
    }
}
