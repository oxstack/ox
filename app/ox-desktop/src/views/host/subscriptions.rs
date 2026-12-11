//! Remaining subscription usage at a glance: the sidebar Usage popover lists
//! every subscription the host's harnesses are signed in to, with each limit
//! window's share used and time to reset, and the Usage button shows the
//! fullest current window.
use super::Host;
use crate::{
    appearance::{Palette, Step},
    kit::{button, col, row, small},
};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{button::Button, progress::Progress};
use ox_desk_core::usage::overview::{self, SubscriptionUsage};
use std::time::Duration;

/// The host bounds how often it reads the stock clients; this only asks.
const POLL: Duration = Duration::from_secs(overview::READ_EVERY_SECS);

#[derive(Default)]
pub(super) struct Subscriptions {
    /// The overview, and whether it came from a host too old to give more than
    /// its bare limit windows.
    usage: Option<(SubscriptionUsage, bool)>,
    attempted: bool,
    loading: bool,
    error: Option<String>,
    poll: Option<Task<()>>,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

impl Host {
    /// Ask while the window is active; an inactive window does not keep the
    /// host reading the stock clients.
    pub(super) fn watch_subscriptions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.subscriptions.poll = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                let alive = this
                    .update_in(cx, |s, window, cx| {
                        if window.is_window_active() || !s.subscriptions.attempted {
                            s.refresh_subscriptions(false, cx);
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
                cx.background_executor().timer(POLL).await;
            }
        }));
    }

    pub(super) fn refresh_subscriptions(&mut self, force: bool, cx: &mut Context<Self>) {
        if self.subscriptions.loading {
            return;
        }
        self.subscriptions.attempted = true;
        self.subscriptions.loading = true;
        let link = self.link.clone();
        let read = cx.background_spawn(async move { link.subscription_usage(force) });
        cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |s, cx| {
                s.subscriptions.loading = false;
                match result {
                    Ok(usage) => {
                        s.subscriptions.usage = Some(usage);
                        s.subscriptions.error = None;
                    }
                    Err(e) => s.subscriptions.error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The sidebar Usage button: the gauge, with the fullest current window's
    /// share beside it once one is known.
    pub(super) fn usage_trigger(&self, p: Palette) -> Button {
        let headline = self
            .subscriptions
            .usage
            .as_ref()
            .and_then(|(usage, _)| overview::headline(usage, now()));
        let Some((harness, window, used)) = headline else {
            return crate::kit::icon(
                p,
                "sidebar-usage-button",
                gpui_component::IconName::ChartPie,
                "Usage",
                true,
                |_, _, _| {},
            );
        };
        let tip = format!("Usage · {harness} {window} {used}% used");
        crate::kit::toolbar_button(
            p,
            "sidebar-usage-button",
            format!("{used}%"),
            true,
            |_, _, _| {},
        )
        .icon(gpui_component::IconName::ChartPie)
        .text_size(p.text(Step::Meta))
        .when(used >= 90, |b| b.text_color(rgb(p.warning)))
        .accessibility_label(tip.clone())
        .tooltip(tip)
    }

    /// The Subscriptions section at the top of the Usage popover.
    pub(super) fn subscription_overview(&self, p: Palette, this: WeakEntity<Self>) -> AnyElement {
        let state = &self.subscriptions;
        let mut panel = col()
            .id("subscription-usage")
            .gap_2()
            .pb_2()
            .border_b_1()
            .border_color(rgb(p.line))
            .child(
                row()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Subscriptions"),
                    )
                    .child(button(
                        p,
                        "subscription-usage-refresh",
                        if state.loading {
                            "Reading…"
                        } else {
                            "Refresh"
                        },
                        false,
                        !state.loading,
                        move |_, _, cx| {
                            let _ = this.update(cx, |s, cx| s.refresh_subscriptions(true, cx));
                        },
                    )),
            );
        if let Some(error) = &state.error {
            panel = panel.child(
                small(p, format!("Could not read usage from the host: {error}"))
                    .text_color(rgb(p.error)),
            );
        }
        let Some((usage, legacy)) = &state.usage else {
            if state.error.is_none() {
                panel = panel.child(small(p, "Reading usage…"));
            }
            return panel.into_any_element();
        };
        if *legacy {
            panel = panel.child(small(
                p,
                "This host is older: update it to see plans and refresh limits.",
            ));
        }
        let accounts = overview::view(usage, now());
        if accounts.is_empty() {
            panel = panel.child(small(
                p,
                "No subscription harness is installed on this host.",
            ));
        }
        for (index, account) in accounts.into_iter().enumerate() {
            panel = panel.child(account_card(p, index, account));
        }
        panel.into_any_element()
    }
}

fn account_card(p: Palette, index: usize, account: overview::AccountView) -> Div {
    let mut card = col().gap_1().pt_1().child(
        row()
            .gap_2()
            .min_w_0()
            .child(
                div()
                    .text_size(p.text(Step::Ui))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(account.title),
            )
            .when_some(account.plan, |r, plan| r.child(small(p, plan).truncate())),
    );
    for (w, window) in account.windows.into_iter().enumerate() {
        card = card
            .child(
                row()
                    .justify_between()
                    .gap_3()
                    .child(small(p, window.label).truncate())
                    .child(
                        div()
                            .font_family("monospace")
                            .text_size(p.text(Step::Meta))
                            .text_color(rgb(if window.warn { p.warning } else { p.fg }))
                            .child(window.amount),
                    ),
            )
            .when_some(window.fraction, |c, fraction| {
                c.child(
                    Progress::new(SharedString::from(format!("subscription-{index}-{w}")))
                        .color(rgb(if window.warn { p.warning } else { p.accent }))
                        .value(100. * fraction),
                )
            })
            .child(small(p, window.reset));
    }
    card.when_some(account.credits, |c, credits| c.child(small(p, credits)))
        .child(small(p, account.status).when(account.stale, |s| s.text_color(rgb(p.warning))))
}
