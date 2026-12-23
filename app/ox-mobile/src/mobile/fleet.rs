use super::{Mobile, Screen, button, remote};
use crate::{
    arcade::{self, Palette, Tone},
    host_card::{CardAction, card_actions},
    host_status::{self, ActivityCounts, counted, resource_summary},
};
use gpui::{
    App, Context, Div, ParentElement as _, Styled as _, Task, Window, div, prelude::FluentBuilder,
    rgb,
};
use gpui_component::Disableable as _;
use ox_desk_core::{
    host_protocol::HostResources,
    routines::{RoutineRequest, RoutineResponse, RoutineRun, RoutineStatus},
    usage::overview::{self, SubscriptionUsage},
};
use ox_host_web::{
    client::{self, PairedClient},
    iroh_link::{self, Reach},
};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

#[derive(Clone)]
pub(super) enum Destination {
    Terminal,
    Approvals,
    Routines(Option<(String, String)>),
    /// One conversation, from Home's All hosts overview.
    Session(ox_desk_core::host_protocol::Scope, String),
    /// Activity's Needs you list, from Home's All hosts overview; Back
    /// returns Home.
    NeedsYou,
    /// That host's own Home, from Hosts or the overview. The host
    /// scope is chosen once the host is current.
    HostHome,
    /// That host's own Home with this search, from an All hosts search.
    HostSearch(gpui::SharedString),
}

const POLL: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct Fleet {
    hosts: HashMap<String, Reading>,
    /// Hosts whose subscription usage a person asked to read again.
    refreshing: std::collections::HashSet<String>,
    watches: Vec<Task<()>>,
    home_routines: Option<(u64, RoutineResponse)>,
    home_watch: Option<Task<()>>,
}

impl Fleet {
    pub(super) fn pause_home(&mut self) {
        self.home_watch = None;
        self.home_routines = None;
    }

    pub(super) fn pause(&mut self) {
        self.watches.clear();
        for reading in self.hosts.values_mut() {
            reading.reachable = None;
            reading.outdated = None;
        }
    }
}

#[derive(Default)]
struct Reading {
    reachable: Option<bool>,
    /// What the host must do first, when it answered but is too old for
    /// this phone.
    outdated: Option<String>,
    /// The path and round trip seen at the last successful poll.
    reach: Option<Reach>,
    resources: Option<(Instant, HostResources)>,
    details: Details,
}

#[derive(Default)]
struct Details {
    activity: Option<ActivityCounts>,
    links: Vec<String>,
    routines: Option<RoutineResponse>,
    /// The host's subscription overview, and whether the host was too old to
    /// give more than its bare limit windows.
    usage: Option<(SubscriptionUsage, bool)>,
}

#[derive(Deserialize)]
struct WorkerLinks {
    hosts: Vec<WorkerLink>,
}

#[derive(Deserialize)]
struct WorkerLink {
    name: String,
}

async fn routine_list(client: &PairedClient) -> Option<RoutineResponse> {
    client
        .settings(json!({
            "action": "routine",
            "request": RoutineRequest::List { project: None },
        }))
        .await
        .ok()
        .and_then(|reply| serde_json::from_value::<RoutineResponse>(reply).ok())
        .filter(|reply| reply.error.is_none() && reply.refreshed_at > 0)
}

/// The worker links and routines on a host's card. Both are signed settings
/// requests; they run at the same time.
fn details(client: &PairedClient) -> (Vec<String>, Option<RoutineResponse>) {
    let Ok(runtime) = client::runtime() else {
        return (Vec::new(), None);
    };
    let links = {
        let client = client.clone();
        runtime.spawn(async move {
            client
                .settings(json!({"action": "worker_links"}))
                .await
                .ok()
                .and_then(|reply| serde_json::from_value::<WorkerLinks>(reply).ok())
                .map_or_else(Vec::new, |reply| {
                    reply.hosts.into_iter().map(|host| host.name).collect()
                })
        })
    };
    let routines = {
        let client = client.clone();
        runtime.spawn(async move { routine_list(&client).await })
    };
    runtime.block_on(async {
        (
            links.await.unwrap_or_default(),
            routines.await.ok().flatten(),
        )
    })
}

fn failed_runs(routines: &RoutineResponse) -> impl Iterator<Item = (&str, &RoutineRun)> {
    routines.definitions.iter().filter_map(|definition| {
        let latest = routines
            .runs
            .iter()
            .filter(|run| run.routine == definition.id)
            .max_by_key(|run| run.scheduled_at)?;
        matches!(
            latest.status,
            RoutineStatus::Failed | RoutineStatus::Interrupted
        )
        .then_some((definition.title.as_str(), latest))
    })
}

impl Mobile {
    pub(super) fn watch_home_routines(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fleet.home_watch = None;
        if !window.is_window_active() {
            return;
        }
        let Some(client) = self
            .client
            .clone()
            .filter(|_| self.directory.routines && self.screen == Screen::Projects)
        else {
            return;
        };
        let epoch = self.pairing_epoch;
        let executor = cx.background_executor().clone();
        self.fleet.home_watch = Some(cx.spawn_in(window, async move |view, cx| {
            loop {
                let client = client.clone();
                let routines = executor
                    .spawn(async move { client::runtime().ok()?.block_on(routine_list(&client)) })
                    .await;
                if view
                    .update_in(cx, |app, _, cx| {
                        if app.pairing_epoch == epoch && app.screen == Screen::Projects {
                            app.fleet.home_routines = routines.map(|routines| (epoch, routines));
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
                executor.timer(POLL).await;
            }
        }));
    }

    pub(super) fn home_routine_activity(
        &self,
        entity: &gpui::Entity<Self>,
        window: &Window,
    ) -> Option<Div> {
        let (epoch, routines) = self.fleet.home_routines.as_ref()?;
        if *epoch != self.pairing_epoch {
            return None;
        }
        let running = routines
            .runs
            .iter()
            .filter(|run| !run.status.terminal())
            .filter_map(|run| {
                let routine = routines
                    .definitions
                    .iter()
                    .find(|routine| routine.id == run.routine)?;
                Some((routine.title.as_str(), "In progress", run))
            });
        let failed =
            failed_runs(routines).map(|(title, run)| (title, routine_failure(run.status), run));
        let mut items = failed.chain(running).take(3).peekable();
        items.peek()?;
        Some(super::column().children(items.map(|(title, status, run)| {
            let key = (run.routine.clone(), run.id.clone());
            button(
                format!("home-routine-run:{}", run.id),
                format!("{title} · {status}"),
            )
            .disabled(self.busy)
            .on_click(window.listener_for(entity, move |app, _, window, cx| {
                app.open_routine_run(Some(key.clone()), false, window, cx);
            }))
        })))
    }

    pub(super) fn open_fleet_destination(
        &mut self,
        destination: Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match destination {
            Destination::Terminal => {
                if let Some(client) = self.client.clone() {
                    self.show_host_terminal(client, Screen::Hosts, window, cx);
                }
            }
            Destination::Approvals => {
                self.open_catalog(window, cx);
                if self.screen == Screen::Catalog {
                    self.catalog_back = Screen::Hosts;
                    self.catalog.show_needs_approval(window, cx);
                }
            }
            Destination::Routines(run) => self.open_routine_run(run, true, window, cx),
            Destination::Session(scope, id) => self.open_overview_session(scope, id, window, cx),
            Destination::NeedsYou => {
                self.catalog.show_needs_approval(window, cx);
                self.open_catalog(window, cx);
            }
            Destination::HostHome | Destination::HostSearch(_) => {
                self.set_home_scope(crate::all_hosts::ScopeChoice::Host, window, cx);
                // Connecting a different host already navigated Home.
                if self.screen != Screen::Projects {
                    self.navigate(Screen::Projects, window, cx);
                }
                // Connecting cleared the search with the previous host's list.
                if let Destination::HostSearch(query) = destination {
                    self.catalog.set_search(query, window, cx);
                }
            }
        }
    }

    /// The buttons on a saved host's card. Activity stays on that host's
    /// Home, under ACTIVITY › See all.
    pub(super) fn fleet_host_actions(
        &self,
        pairing: &str,
        index: usize,
        open: bool,
        cx: &mut Context<Self>,
    ) -> Vec<impl gpui::IntoElement> {
        let current = self.pairing.as_deref() == Some(pairing);
        let routines = (current && self.directory.routines)
            || self.fleet.hosts.get(pairing).is_some_and(|reading| {
                reading.reachable == Some(true) && reading.details.routines.is_some()
            });
        card_actions(open, routines)
            .into_iter()
            .map(|action| {
                let pairing = pairing.to_owned();
                let (id, destination) = match action {
                    CardAction::Home | CardAction::Switch => ("host", Destination::HostHome),
                    CardAction::Terminal => ("host-terminal", Destination::Terminal),
                    CardAction::Routines => ("fleet-routines", Destination::Routines(None)),
                };
                button((id, index), action.label())
                    .disabled(self.busy)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.open_paired_host(pairing.clone(), destination.clone(), window, cx)
                    }))
            })
            .collect()
    }

    pub(super) fn watch_fleet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fleet.pause();
        if self.screen != Screen::Hosts || !window.is_window_active() {
            // Only the current host's reads go on; the others' links close.
            remote::close_read_links(self.client.as_ref().map(|client| client.local_pairing_id()));
            return;
        }
        self.fleet.hosts.retain(|pairing, _| {
            self.hosts
                .iter()
                .any(|host| !host.legacy && host.pairing == *pairing)
        });
        let executor = cx.background_executor().clone();
        for host in self.hosts.iter().filter(|host| !host.legacy) {
            let pairing = host.pairing.clone();
            let executor = executor.clone();
            self.fleet
                .watches
                .push(cx.spawn_in(window, async move |view, cx| {
                    let mut cached_client = None;
                    loop {
                        let key = pairing.clone();
                        let existing = cached_client.clone();
                        let result = executor
                            .spawn(async move {
                                let client = match existing {
                                    Some(client) => client,
                                    None => remote::paired_read_client(&key)?,
                                };
                                let summary = remote::fleet_summary(&client)?;
                                Ok::<_, std::io::Error>((client, summary))
                            })
                            .await;
                        match &result {
                            Ok((client, _)) => cached_client = Some(client.clone()),
                            Err(_) => cached_client = None,
                        }
                        let Ok(()) = view.update_in(cx, |app, _, cx| {
                            let reading = app.fleet.hosts.entry(pairing.clone()).or_default();
                            reading.reachable = Some(result.is_ok());
                            reading.outdated =
                                result.as_ref().err().and_then(host_status::needs_update);
                            reading.reach = result
                                .as_ref()
                                .ok()
                                .and_then(|(client, _)| iroh_link::reach(client.origin()));
                            if let Ok((_, summary)) = &result {
                                reading.resources = summary
                                    .resources
                                    .clone()
                                    .map(|resources| (Instant::now(), resources));
                                reading.details.activity = Some(summary.activity);
                                // A summary without usage keeps the last overview;
                                // each row says how old its numbers are.
                                if let Some(usage) = summary.subscription_usage.clone() {
                                    reading.details.usage = Some((usage, false));
                                }
                            }
                            cx.notify();
                        }) else {
                            break;
                        };
                        if let Ok((client, _)) = result {
                            let (links, routines) =
                                executor.spawn(async move { details(&client) }).await;
                            if view
                                .update_in(cx, |app, _, cx| {
                                    if let Some(reading) = app.fleet.hosts.get_mut(&pairing) {
                                        reading.details.links = links;
                                        reading.details.routines = routines;
                                    }
                                    cx.notify();
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                        executor.timer(POLL).await;
                    }
                }));
        }
    }

    /// A host's state in the host order editor: whether it is the current
    /// host, and what the Hosts tab last read about it.
    pub(super) fn host_order_state(&self, pairing: &str) -> String {
        let reading = self.fleet.hosts.get(pairing);
        let state = match reading.and_then(|reading| reading.reachable) {
            Some(true) => Some("Online"),
            Some(false) if reading.is_some_and(|reading| reading.outdated.is_some()) => {
                Some("Needs an update")
            }
            Some(false) => Some("Unreachable"),
            None => None,
        };
        let current = (self.pairing.as_deref() == Some(pairing)).then_some("Current host");
        let address = self
            .hosts
            .iter()
            .find(|host| host.pairing == pairing)
            .map(|host| ox_host_web::short_address(&host.origin));
        current
            .into_iter()
            .chain(state)
            .map(str::to_owned)
            .reduce(|a, b| format!("{a} · {b}"))
            .or(address)
            .unwrap_or_default()
    }

    /// What needs the user on a host, from the Hosts tab's last poll.
    pub(super) fn fleet_approvals(&self, pairing: &str) -> Option<usize> {
        let reading = self.fleet.hosts.get(pairing)?;
        (reading.reachable == Some(true))
            .then_some(reading.details.activity.as_ref()?)
            .map(|activity| activity.approvals)
    }

    pub(super) fn fleet_overview(&self, cx: &mut Context<Self>) -> Option<Div> {
        let total = self.hosts.iter().filter(|host| !host.legacy).count();
        if total == 0 {
            return None;
        }
        let readings = self.fleet.hosts.values();
        let online = readings
            .clone()
            .filter(|reading| reading.reachable == Some(true))
            .count();
        let outdated = readings
            .clone()
            .filter(|reading| reading.reachable == Some(false) && reading.outdated.is_some())
            .count();
        let unreachable = readings
            .filter(|reading| reading.reachable == Some(false) && reading.outdated.is_none())
            .count();
        let mut components = vec![format!("{online} reachable")];
        if outdated > 0 {
            let verb = if outdated == 1 { "needs" } else { "need" };
            components.push(format!("{outdated} {verb} an update"));
        }
        if unreachable > 0 {
            components.push(format!("{unreachable} unreachable"));
        }
        let known = online + outdated + unreachable;
        if total > known {
            components.push(format!("{} checking", total - known));
        }
        let palette = Palette::get(cx);
        let mut overview = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(note(components.join(" · "), palette));
        let mut attention = div().flex().flex_col().gap_2();
        let mut has_attention = false;
        for (index, host) in self
            .ordered_hosts()
            .into_iter()
            .enumerate()
            .filter(|(_, host)| !host.legacy)
        {
            let reading = self
                .fleet
                .hosts
                .get(&host.pairing)
                .filter(|reading| reading.reachable == Some(true));
            let name = host
                .name
                .clone()
                .unwrap_or_else(|| ox_host_web::short_address(&host.origin));
            let approvals = if self.pairing.as_deref() == Some(host.pairing.as_str())
                && self.catalog.is_active()
                && !self.catalog.disconnected()
            {
                self.catalog.visible_waiting_count()
            } else {
                reading
                    .and_then(|reading| reading.details.activity.as_ref())
                    .map_or(0, |activity| activity.approvals)
            };
            if approvals > 0 {
                has_attention = true;
                let pairing = host.pairing.clone();
                attention = attention.child(
                    button(
                        ("fleet-approvals", index),
                        format!("{name} · {}", counted(approvals, "needs you", "need you")),
                    )
                    .disabled(self.busy)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.open_paired_host(pairing.clone(), Destination::Approvals, window, cx);
                    })),
                );
            }
            if let Some(routines) = reading.and_then(|reading| reading.details.routines.as_ref()) {
                for (title, run) in failed_runs(routines) {
                    has_attention = true;
                    let pairing = host.pairing.clone();
                    let destination =
                        Destination::Routines(Some((run.routine.clone(), run.id.clone())));
                    let status = routine_failure(run.status);
                    attention = attention.child(
                        button(
                            format!("fleet-routine-attention:{index}:{}", run.id),
                            format!("{name} · {status} · {title}"),
                        )
                        .disabled(self.busy)
                        .on_click(cx.listener(
                            move |app, _, window, cx| {
                                app.open_paired_host(
                                    pairing.clone(),
                                    destination.clone(),
                                    window,
                                    cx,
                                );
                            },
                        )),
                    );
                }
            }
        }
        if has_attention {
            overview = overview
                .child(arcade::section_rule(palette, "NEEDS ATTENTION", cx))
                .child(attention);
        }
        Some(overview)
    }

    pub(super) fn fleet_host_reading(
        &self,
        pairing: &str,
        cx: &App,
    ) -> impl IntoIterator<Item = Div> {
        let palette = Palette::get(cx);
        let reading = self.fleet.hosts.get(pairing);
        let reachable = reading.and_then(|reading| reading.reachable);
        // The path right now when this phone holds a connection, else the
        // one the last poll saw.
        let reach = self
            .hosts
            .iter()
            .find(|host| host.pairing == pairing)
            .and_then(|host| iroh_link::reach(&host.origin))
            .or_else(|| reading.and_then(|reading| reading.reach.clone()));
        let mut rows = vec![note(
            match (reachable, reach) {
                (Some(true), Some(reach)) => format!("Online · {}", reach.short()),
                (Some(true), None) => "Online".to_owned(),
                (Some(false), _) => match reading.and_then(|reading| reading.outdated.as_ref()) {
                    Some(update) => format!("Needs an update · {update}"),
                    None => "Unreachable".to_owned(),
                },
                (None, _) => "Checking connection…".to_owned(),
            },
            palette,
        )];
        if let Some((at, resources)) = reading.and_then(|reading| reading.resources.as_ref()) {
            let summary = resource_summary(resources);
            if !summary.is_empty() {
                let age = at.elapsed().as_secs();
                let qualifier = if reachable == Some(true) && age < 2 * POLL.as_secs() {
                    format!("Checked {age}s ago")
                } else {
                    format!("Last known · checked {}m {}s ago", age / 60, age % 60)
                };
                rows.push(note(format!("{summary} · {qualifier}"), palette));
            }
            if reachable == Some(true) {
                rows.push(note(
                    counted(
                        resources.running_workers,
                        "worker running",
                        "workers running",
                    ),
                    palette,
                ));
            }
        } else if reachable == Some(true) {
            rows.push(note("Resource readings unavailable", palette));
        }
        if let Some(reading) = reading.filter(|reading| reading.reachable == Some(true)) {
            if let Some(activity) = &reading.details.activity {
                rows.push(note(
                    counted(activity.running, "session running", "sessions running"),
                    palette,
                ));
            }
            if !reading.details.links.is_empty() {
                rows.push(note(
                    format!("Worker links · {}", reading.details.links.join(", ")),
                    palette,
                ));
            }
            if let Some(routines) = &reading.details.routines {
                let running = routines
                    .runs
                    .iter()
                    .filter(|run| !run.status.terminal())
                    .count();
                if running > 0 {
                    rows.push(note(
                        counted(running, "routine running", "routines running"),
                        palette,
                    ));
                }
                if let Some(next) = routines.next_by_routine.values().min() {
                    rows.push(note(
                        format!("Next routine · {}", super::routines::format_time(*next)),
                        palette,
                    ));
                }
            }
        }
        rows
    }

    /// Read a host's subscription usage again now, as far as the host allows.
    fn refresh_fleet_usage(
        &mut self,
        pairing: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.fleet.refreshing.insert(pairing.clone()) {
            return;
        }
        cx.notify();
        let executor = cx.background_executor().clone();
        cx.spawn_in(window, async move |view, cx| {
            let key = pairing.clone();
            let result = executor
                .spawn(async move {
                    let client = remote::paired_read_client(&key)?;
                    remote::subscription_usage(&client)
                })
                .await;
            let _ = view.update_in(cx, |app, _, cx| {
                app.fleet.refreshing.remove(&pairing);
                if let Ok(usage) = result {
                    app.fleet.hosts.entry(pairing).or_default().details.usage = Some(usage);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Each subscription the host's harnesses are signed in to: its plan, each
    /// limit window's share used and time to reset, and how current that is.
    pub(super) fn fleet_host_usage(
        &self,
        pairing: &str,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let (usage, legacy) = self.fleet.hosts.get(pairing)?.details.usage.as_ref()?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs() as i64);
        let accounts = overview::view(usage, now);
        if accounts.is_empty() && !legacy {
            return None;
        }
        let palette = Palette::get(cx);
        let refreshing = self.fleet.refreshing.contains(pairing);
        let mut section = div()
            .flex()
            .flex_col()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(rgb(palette.line))
            .child(arcade::eyebrow(palette, Tone::Accent, "SUBSCRIPTIONS", cx));
        if *legacy {
            section = section.child(note(
                "Update OX on this host to see plans and refresh limits.",
                palette,
            ));
        }
        for (account_index, account) in accounts.into_iter().enumerate() {
            section = section.child(usage_account(palette, index, account_index, account, cx));
        }
        let pairing = pairing.to_owned();
        Some(
            section.child(
                div().flex().flex_wrap().gap_2().child(
                    button(
                        ("fleet-usage-refresh", index),
                        if refreshing {
                            "Reading usage…"
                        } else {
                            "Refresh usage"
                        },
                    )
                    .disabled(self.busy || refreshing || *legacy)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.refresh_fleet_usage(pairing.clone(), window, cx)
                    })),
                ),
            ),
        )
    }

    pub(super) fn fleet_current_host_actions(&self, cx: &mut Context<Self>) -> Option<Div> {
        self.client.as_ref()?;
        let palette = Palette::get(cx);
        let one_host = self.hosts.iter().filter(|host| !host.legacy).count() == 1;
        Some(
            arcade::card(palette)
                .child(arcade::eyebrow(palette, Tone::Accent, "CURRENT HOST", cx))
                .when(one_host, |view| {
                    view.child(note(
                        "Link a worker to offload builds and tests or use another platform.",
                        palette,
                    ))
                })
                .child(
                    button(
                        "fleet-worker-links",
                        if one_host {
                            "Link a worker"
                        } else {
                            "Worker links"
                        },
                    )
                    .on_click(cx.listener(|app, _, window, cx| app.open_worker_links(window, cx))),
                ),
        )
    }
}

fn routine_failure(status: RoutineStatus) -> &'static str {
    if status == RoutineStatus::Interrupted {
        "Interrupted"
    } else {
        "Failed"
    }
}

fn usage_account(
    palette: Palette,
    host: usize,
    index: usize,
    account: overview::AccountView,
    cx: &App,
) -> Div {
    let mono = gpui_component::ActiveTheme::theme(cx)
        .mono_font_family
        .clone();
    let mut card = div().flex().flex_col().gap_1().child(
        div()
            .flex()
            .flex_wrap()
            .items_baseline()
            .gap_2()
            .min_w_0()
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(account.title),
            )
            .when_some(account.plan, |row, plan| {
                row.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child(plan),
                )
            }),
    );
    for (w, window) in account.windows.into_iter().enumerate() {
        let tone = if window.warn {
            palette.warning
        } else {
            palette.accent
        };
        card = card
            .child(
                div()
                    .flex()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .child(window.label),
                    )
                    .child(
                        div()
                            .font_family(mono.clone())
                            .text_sm()
                            .text_color(rgb(if window.warn {
                                palette.warning
                            } else {
                                palette.fg
                            }))
                            .child(window.amount),
                    ),
            )
            .when_some(window.fraction, |card, fraction| {
                card.child(
                    gpui_component::progress::Progress::new(gpui::SharedString::from(format!(
                        "fleet-usage-{host}-{index}-{w}"
                    )))
                    .color(rgb(tone))
                    .value(100. * fraction),
                )
            })
            .child(note(window.reset, palette).text_xs());
    }
    card.when_some(account.credits, |card, credits| {
        card.child(note(credits, palette).text_xs())
    })
    .child(
        note(account.status, palette)
            .text_xs()
            .when(account.stale, |status| {
                status.text_color(rgb(palette.warning))
            }),
    )
}

fn note(text: impl Into<gpui::SharedString>, palette: Palette) -> Div {
    div()
        .text_sm()
        .text_color(rgb(palette.muted))
        .child(text.into())
}
