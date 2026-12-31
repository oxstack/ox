use crate::{
    arcade::{self, Palette, Tone},
    host_behavior::{
        agent_start_choices, automatic_titles_choices, idle_minutes_choices, policy_after,
        sessions_summary, terminal_worker_ceiling_choices, worker_request_choices,
    },
    mobile::{Mobile, button, scroll},
};
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder as _, rgb,
};
use gpui_component::{Disableable as _, Selectable as _};
use ox_desk_core::{
    desktop_behavior::{self, Behavior, Outcome, Snapshot},
    host_policy::HostPolicy,
    modes::Level,
    runtime::{Access, Runtime},
};
use ox_host_web::client::{self, PairedClient};
use serde::Deserialize;
use std::io;

#[derive(Default)]
pub(super) struct State {
    current: Option<HostPolicy>,
    selected: Option<HostPolicy>,
    error: Option<String>,
    saved: bool,
    behavior: Option<Behavior>,
    behavior_error: Option<String>,
    behavior_saved: bool,
    behavior_saving: bool,
    generation: u64,
    request: Option<Task<()>>,
    behavior_request: Option<Task<()>>,
}

impl State {
    /// Drop everything shown for the previous host.
    pub(super) fn reset(&mut self) {
        *self = Self {
            generation: self.generation.wrapping_add(1),
            ..Self::default()
        };
    }

    /// Stop waiting for replies and drop an unsaved choice and its messages.
    /// The host's last values stay for the row on Settings.
    pub(super) fn leave(&mut self) {
        *self = Self {
            current: self.current,
            selected: self.current,
            behavior: self.behavior,
            generation: self.generation.wrapping_add(1),
            ..Self::default()
        };
    }

    pub(super) fn summary(&self) -> Option<String> {
        sessions_summary(self.current, self.behavior)
    }

    pub(super) fn reading(&self) -> bool {
        self.request.is_some() || self.behavior_request.is_some()
    }

    fn edit(&self) -> Option<(HostPolicy, HostPolicy)> {
        let before = self.current?;
        let selected = self.selected?;
        (before != selected && self.request.is_none()).then_some((before, selected))
    }
}

#[derive(Deserialize)]
struct Reply {
    policy: HostPolicy,
}

async fn request(
    client: PairedClient,
    edit: Option<(HostPolicy, HostPolicy)>,
) -> io::Result<HostPolicy> {
    let request = match edit {
        Some((before, set)) => serde_json::json!({
            "action": "host_mode_policy", "before": before, "set": set,
        }),
        None => serde_json::json!({"action": "host_mode_policy"}),
    };
    let reply: Reply = serde_json::from_value(client.settings(request).await?)?;
    Ok(reply.policy)
}

async fn read_behavior_request(client: PairedClient) -> io::Result<Behavior> {
    let reply = client
        .settings(serde_json::json!({"action": "read_behavior"}))
        .await?;
    let snapshot: Snapshot = serde_json::from_value(reply).map_err(io::Error::other)?;
    Ok(snapshot.behavior)
}

async fn save_behavior_request(
    client: PairedClient,
    current: Behavior,
    next: Behavior,
) -> io::Result<Outcome> {
    let revision = desktop_behavior::revision(current);
    let reply = client
        .settings(serde_json::json!({
            "action": "save_behavior",
            "revision": revision,
            "behavior": next,
        }))
        .await?;
    serde_json::from_value(reply).map_err(io::Error::other)
}

pub(super) fn read(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    if app.details.policy.request.is_none() {
        send(app, None, window, cx);
    }
    if app.details.policy.behavior_request.is_none() {
        read_behavior(app, window, cx);
    }
}

fn read_behavior(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    let state = &mut app.details.policy;
    let Some(client) = app
        .client
        .clone()
        .filter(|_| state.behavior_request.is_none())
    else {
        return;
    };
    let pairing = client.local_pairing_id().to_owned();
    let generation = state.generation;
    state.behavior_error = None;
    state.behavior_saved = false;
    state.behavior_saving = false;
    let task =
        cx.background_spawn(
            async move { client::runtime()?.block_on(read_behavior_request(client)) },
        );
    state.behavior_request = Some(cx.spawn_in(window, async move |view, cx| {
        let result = task.await;
        let _ = view.update_in(cx, |app, _, cx| {
            let state = &mut app.details.policy;
            if state.generation != generation
                || app
                    .client
                    .as_ref()
                    .is_none_or(|client| client.local_pairing_id() != pairing)
            {
                return;
            }
            state.behavior_request = None;
            match result {
                Ok(behavior) => {
                    state.behavior = Some(behavior);
                    state.behavior_error = None;
                }
                Err(error) => {
                    state.behavior_error = Some(error.to_string());
                }
            }
            cx.notify();
        });
    }));
    cx.notify();
}

fn save_behavior(
    app: &mut Mobile,
    current: Behavior,
    next: Behavior,
    window: &mut Window,
    cx: &mut Context<Mobile>,
) {
    if current == next {
        return;
    }
    let state = &mut app.details.policy;
    let Some(client) = app
        .client
        .clone()
        .filter(|_| state.behavior_request.is_none())
    else {
        return;
    };
    let pairing = client.local_pairing_id().to_owned();
    let generation = state.generation;
    state.behavior_error = None;
    state.behavior_saved = false;
    state.behavior_saving = true;
    let task = cx.background_spawn(async move {
        client::runtime()?.block_on(save_behavior_request(client, current, next))
    });
    state.behavior_request = Some(cx.spawn_in(window, async move |view, cx| {
        let result = task.await;
        let _ = view.update_in(cx, |app, window, cx| {
            let state = &mut app.details.policy;
            if state.generation != generation
                || app
                    .client
                    .as_ref()
                    .is_none_or(|client| client.local_pairing_id() != pairing)
            {
                return;
            }
            state.behavior_request = None;
            state.behavior_saving = false;
            match result {
                Ok(Outcome::Applied) => {
                    state.behavior = Some(next);
                    state.behavior_saved = true;
                    state.behavior_error = None;
                }
                Ok(Outcome::ChangedOnDisk { .. }) => {
                    state.behavior_error = Some(
                        "Preferences changed on another device. Refreshing current defaults."
                            .into(),
                    );
                    read_behavior(app, window, cx);
                    return;
                }
                Err(error) => {
                    state.behavior_error = Some(error.to_string());
                }
            }
            cx.notify();
        });
    }));
    cx.notify();
}

fn send(
    app: &mut Mobile,
    edit: Option<(HostPolicy, HostPolicy)>,
    window: &mut Window,
    cx: &mut Context<Mobile>,
) {
    let state = &mut app.details.policy;
    let Some(client) = app.client.clone().filter(|_| state.request.is_none()) else {
        return;
    };
    let pairing = client.local_pairing_id().to_owned();
    let generation = state.generation;
    state.error = None;
    state.saved = false;
    let task =
        cx.background_spawn(async move { client::runtime()?.block_on(request(client, edit)) });
    state.request = Some(cx.spawn_in(window, async move |view, cx| {
        let result = task.await;
        let _ = view.update_in(cx, |app, _, cx| {
            let state = &mut app.details.policy;
            if state.generation != generation
                || app
                    .client
                    .as_ref()
                    .is_none_or(|client| client.local_pairing_id() != pairing)
            {
                return;
            }
            state.request = None;
            state.current =
                policy_after(state.current, result.as_ref().ok().copied(), edit.is_some());
            match result {
                Ok(policy) => {
                    state.selected = Some(policy);
                    state.saved = edit.is_some();
                }
                Err(error) => {
                    // A choice not yet saved survives a failed refresh.
                    state.selected = state.current.and(state.selected);
                    state.error = Some(if error.kind() == io::ErrorKind::AlreadyExists {
                        "This host's starting mode changed. Refresh and choose again.".into()
                    } else if edit.is_some() && error.kind() == io::ErrorKind::InvalidInput {
                        "The host refused the change. Update OX on the host and try again.".into()
                    } else {
                        error.to_string()
                    });
                }
            }
            cx.notify();
        });
    }));
    cx.notify();
}

/// The host's default starting mode for every agent.
fn start_mode_card(app: &Mobile, cx: &mut Context<Mobile>) -> gpui::Div {
    let palette = Palette::get(cx);
    let state = &app.details.policy;
    let busy = state.request.is_some();
    let generation = state.generation;
    let edit = state.edit();
    let pairing = app
        .client
        .as_ref()
        .map(|client| client.local_pairing_id().to_owned());
    let mut card = arcade::card(palette).child(
        div()
            .text_sm()
            .text_color(rgb(palette.muted))
            .child(
                "Sets the default starting mode for new sessions on this host. You can still choose any mode per session.",
            ),
    );
    if let Some(current) = state.current {
        let is_yolo = current == HostPolicy::AlwaysYolo;
        card = card
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(arcade::eyebrow(palette, Tone::Muted, "ON THIS HOST", cx))
                    .child(arcade::status_pill(
                        palette,
                        if is_yolo { Tone::Warning } else { Tone::Accent },
                        current.label().to_uppercase(),
                        cx,
                    )),
            )
            .child(
                div().flex().flex_wrap().gap_2().children(
                    HostPolicy::ALL
                        .into_iter()
                        .enumerate()
                        .map(|(index, choice)| {
                            button(("host-start-mode", index), choice.label())
                                .selected(state.selected == Some(choice))
                                .disabled(busy)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    let state = &mut app.details.policy;
                                    if state.generation == generation
                                        && state.current == Some(current)
                                        && state.request.is_none()
                                    {
                                        arcade::haptics::trigger(
                                            if choice == HostPolicy::AlwaysYolo {
                                                arcade::haptics::Haptic::Warning
                                            } else {
                                                arcade::haptics::Haptic::Light
                                            },
                                        );
                                        state.selected = Some(choice);
                                        state.saved = false;
                                        cx.notify();
                                    }
                                }))
                        }),
                ),
            )
            .when(state.selected == Some(HostPolicy::AlwaysYolo), |view| {
                view.child(arcade::banner(
                    palette,
                    Tone::Warning,
                    "DEFAULT: YOLO",
                    "Starts new sessions in YOLO without permission prompts unless you choose another mode.",
                    cx,
                ))
            })
            .when(
                state.selected == Some(HostPolicy::YoloAsksEveryTime),
                |view| {
                    view.child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(
                                "Requires confirmation on a paired device before each new entry into YOLO.",
                            ),
                    )
                },
            )
            .child(
                button("save-host-start-mode", "Save default starting mode")
                    .w_full()
                    .disabled(edit.is_none() || pairing.is_none())
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if let Some(edit) = edit
                            && app.details.policy.generation == generation
                            && app.details.policy.edit() == Some(edit)
                            && app.client.as_ref().map(PairedClient::local_pairing_id)
                                == pairing.as_deref()
                        {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                            send(app, Some(edit), window, cx);
                        }
                    })),
            );
    }

    card.when(busy, |view| {
        view.child(arcade::banner(
            palette,
            Tone::Accent,
            "CONTACTING HOST",
            "Contacting host…",
            cx,
        ))
    })
    .when(state.saved, |view| {
        view.child(arcade::banner_dismiss(
            palette,
            Tone::Success,
            "SAVED",
            "Saved on the host.",
            "dismiss-host-policy-saved",
            cx.listener(|app, _, _, cx| {
                app.details.policy.saved = false;
                cx.notify();
            }),
            cx,
        ))
    })
    .when_some(state.error.clone(), |view, error| {
        view.child(arcade::banner_dismiss(
            palette,
            Tone::Error,
            "POLICY ERROR",
            error,
            "dismiss-host-policy-error",
            cx.listener(|app, _, _, cx| {
                app.details.policy.error = None;
                cx.notify();
            }),
            cx,
        ))
    })
    .child(
        button("refresh-host-start-mode", "Refresh default starting mode")
            .w_full()
            .disabled(busy)
            .on_click(cx.listener(|app, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                send(app, None, window, cx);
            })),
    )
}

/// One choice that replaces the host's saved behavior. `careful` choices, such
/// as YOLO, answer the tap with a warning haptic.
struct Choice {
    label: &'static str,
    next: Behavior,
    careful: bool,
}

impl Choice {
    fn plain((label, next): (&'static str, Behavior)) -> Self {
        Self {
            label,
            next,
            careful: false,
        }
    }
}

fn choice_row(
    id: &'static str,
    app: &Mobile,
    behavior: Behavior,
    choices: impl IntoIterator<Item = Choice>,
    cx: &mut Context<Mobile>,
) -> gpui::Div {
    let state = &app.details.policy;
    let busy = state.behavior_request.is_some();
    let generation = state.generation;
    let mut row = div().flex().flex_wrap().gap_2();
    for (index, choice) in choices.into_iter().enumerate() {
        let Choice {
            label,
            next,
            careful,
        } = choice;
        row = row.child(
            button((id, index), label)
                .selected(next == behavior)
                .disabled(busy)
                .on_click(cx.listener(move |app, _, window, cx| {
                    let state = &app.details.policy;
                    if state.generation == generation
                        && state.behavior == Some(behavior)
                        && state.behavior_request.is_none()
                    {
                        arcade::haptics::trigger(if careful {
                            arcade::haptics::Haptic::Warning
                        } else {
                            arcade::haptics::Haptic::Light
                        });
                        save_behavior(app, behavior, next, window, cx);
                    }
                })),
        );
    }
    row
}

fn caption(palette: Palette, text: &'static str) -> gpui::Div {
    div().text_xs().text_color(rgb(palette.muted)).child(text)
}

fn agents_card(app: &Mobile, behavior: Behavior, cx: &mut Context<Mobile>) -> gpui::Div {
    let palette = Palette::get(cx);
    let fixed = app
        .details
        .policy
        .current
        .is_some_and(|policy| policy != HostPolicy::FollowInterface);
    let mut card = arcade::card(palette).child(
        div()
            .text_sm()
            .text_color(rgb(palette.muted))
            .child(if fixed {
                "Not used now: this host's default starting mode above applies to every agent. Choose Follow interface there to use these."
            } else {
                "How each agent starts a new session on this host. You can still choose any mode per session."
            }),
    );
    for (id, runtime, heading) in [
        ("agent-start-claude", Runtime::Claude, "NEW CLAUDE SESSIONS"),
        ("agent-start-codex", Runtime::Codex, "NEW CODEX SESSIONS"),
        (
            "agent-start-antigravity",
            Runtime::Antigravity,
            "NEW ANTIGRAVITY SESSIONS",
        ),
        (
            "agent-start-opencode",
            Runtime::OpenCode,
            "NEW OPENCODE SESSIONS",
        ),
        ("agent-start-oxa", Runtime::Oxa, "NEW OXA SESSIONS"),
    ] {
        let choices =
            agent_start_choices(runtime, behavior)
                .into_iter()
                .map(|(label, mode, next)| Choice {
                    label,
                    next,
                    careful: mode.is_some_and(Access::bypasses_permissions),
                });
        card = card
            .child(arcade::eyebrow(palette, Tone::Accent, heading, cx))
            .child(choice_row(id, app, behavior, choices, cx));
    }
    card
}

fn workers_card(app: &Mobile, behavior: Behavior, cx: &mut Context<Mobile>) -> gpui::Div {
    let palette = Palette::get(cx);
    arcade::card(palette)
        .child(arcade::eyebrow(palette, Tone::Accent, "WORKER REQUESTS", cx))
        .child(choice_row(
            "worker-requests",
            app,
            behavior,
            worker_request_choices(behavior).map(Choice::plain),
            cx,
        ))
        .child(caption(
            palette,
            "A parent agent answers its workers' questions, and approves their actions when its own mode runs without asking you (Auto, Auto-review or YOLO). Read-only workers, secrets, lasting rules and YOLO always ask you. You can still answer any request yourself. A project's worker rules can override this.",
        ))
        .child(arcade::eyebrow(
            palette,
            Tone::Accent,
            "TERMINAL WORKER PERMISSION CEILING",
            cx,
        ))
        .child(choice_row(
            "host-terminal-worker-ceiling",
            app,
            behavior,
            terminal_worker_ceiling_choices(behavior)
                .into_iter()
                .map(|(label, level, next)| Choice {
                    label,
                    next,
                    careful: level == Level::Yolo,
                }),
            cx,
        ))
        .child(caption(
            palette,
            "Highest permission mode allowed for workers started from a terminal session on this host.",
        ))
}

fn sessions_card(app: &Mobile, behavior: Behavior, cx: &mut Context<Mobile>) -> gpui::Div {
    let palette = Palette::get(cx);
    arcade::card(palette)
        .child(arcade::eyebrow(
            palette,
            Tone::Accent,
            "END IDLE SESSIONS",
            cx,
        ))
        .child(choice_row(
            "host-idle-minutes",
            app,
            behavior,
            idle_minutes_choices(behavior).map(Choice::plain),
            cx,
        ))
        .child(caption(
            palette,
            "Sessions with a running turn, a pending approval or a worker are never ended.",
        ))
        .child(arcade::eyebrow(
            palette,
            Tone::Accent,
            "AUTOMATIC SESSION TITLES",
            cx,
        ))
        .child(choice_row(
            "host-automatic-titles",
            app,
            behavior,
            automatic_titles_choices(behavior).map(Choice::plain),
            cx,
        ))
}

/// Whether the per-agent, worker and session choices reached the host, and
/// the way to read them again.
fn behavior_status(app: &Mobile, cx: &mut Context<Mobile>) -> gpui::Div {
    let palette = Palette::get(cx);
    let state = &app.details.policy;
    let busy = state.behavior_request.is_some();
    let pill = if state.behavior_saving {
        Some((Tone::Accent, "SYNCING"))
    } else if state.behavior_saved {
        Some((Tone::Success, "SAVED"))
    } else {
        None
    };
    arcade::card(palette)
        .when_some(pill, |card, (tone, label)| {
            card.child(
                div()
                    .flex()
                    .child(arcade::status_pill(palette, tone, label, cx)),
            )
        })
        .when(busy && state.behavior.is_none(), |card| {
            card.child(arcade::banner(
                palette,
                Tone::Accent,
                "LOADING",
                "Loading agent and session settings from the host…",
                cx,
            ))
        })
        .when_some(state.behavior_error.clone(), |card, error| {
            card.child(arcade::banner_dismiss(
                palette,
                Tone::Error,
                "SETTINGS ERROR",
                error,
                "dismiss-host-defaults-error",
                cx.listener(|app, _, _, cx| {
                    app.details.policy.behavior_error = None;
                    cx.notify();
                }),
                cx,
            ))
        })
        .child(
            button("refresh-agent-start-defaults", "Refresh agent settings")
                .w_full()
                .disabled(busy)
                .on_click(cx.listener(|app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    read_behavior(app, window, cx);
                })),
        )
}

/// Settings › Agents & sessions. Each card is a direct child of the scroll
/// container, as on Settings.
pub(super) fn screen(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    let mut view = scroll("agents-sessions")
        .child(super::section("Default starting mode", cx))
        .child(start_mode_card(app, cx));
    if let Some(behavior) = app.details.policy.behavior {
        view = view
            .child(super::section("Per agent", cx))
            .child(agents_card(app, behavior, cx))
            .child(super::section("Workers", cx))
            .child(workers_card(app, behavior, cx))
            .child(super::section("Sessions", cx))
            .child(sessions_card(app, behavior, cx));
    }
    view.child(behavior_status(app, cx))
        .child(super::section("Remote terminals", cx))
        .child(super::confirm_terminal_card(app, cx))
}

pub(crate) fn suggest_cache_ttl_compaction(app: &Mobile) -> bool {
    app.details
        .policy
        .behavior
        .map_or(true, |b| b.suggest_cache_ttl_compaction)
}

pub(crate) fn cache_compaction_settings_card(app: &Mobile, cx: &mut Context<Mobile>) -> gpui::Div {
    use gpui_component::switch::Switch;
    let palette = Palette::get(cx);
    let state = &app.details.policy;
    let busy = state.behavior_request.is_some();
    let current = state.behavior;
    let checked = current.map_or(true, |b| b.suggest_cache_ttl_compaction);
    let mut card = arcade::card(palette)
        .child(
            div()
                .flex()
                .items_center()
                .min_h(gpui::px(arcade::TOUCH_TARGET))
                .child(
                    Switch::new("prompt-cache-idle-compaction")
                        .label("Prompt-cache idle compaction")
                        .checked(checked)
                        .disabled(busy || current.is_none())
                        .on_change(cx.listener(|app, enabled: &bool, window, cx| {
                            let Some(current) = app.details.policy.behavior else {
                                return;
                            };
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            save_behavior(
                                app,
                                current,
                                Behavior {
                                    suggest_cache_ttl_compaction: *enabled,
                                    ..current
                                },
                                window,
                                cx,
                            );
                        })),
                ),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgb(palette.muted))
                .child("Suggest compacting idle threads over 150k tokens before the prompt cache expires. Compaction never runs automatically."),
        );
    if current.is_none() && !busy && app.client.is_some() {
        card = card.child(
            button("refresh-cache-compaction-setting", "Load setting").on_click(cx.listener(
                |app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    read_behavior(app, window, cx);
                },
            )),
        );
    }
    card
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::desktop_behavior::WorkerApprovals;

    #[test]
    fn worker_request_choices_change_only_who_answers() {
        let base = Behavior {
            claude_start: Some(Access::BypassPermissions),
            ..Behavior::default()
        };
        let [(_, parent), (_, operator)] = worker_request_choices(base);
        assert_eq!(parent, base, "the default is the parent agent");
        assert_eq!(operator.worker_approvals, WorkerApprovals::Operator);
        assert_eq!(
            Behavior {
                worker_approvals: WorkerApprovals::Parent,
                ..operator
            },
            base
        );
    }

    #[test]
    fn per_agent_start_choices_offer_the_default_and_yolo_for_each_runtime() {
        let base = Behavior::default();
        for runtime in Runtime::ALL {
            let choices = agent_start_choices(runtime, base);
            assert_eq!(
                choices[0].0,
                if runtime == Runtime::Oxa {
                    "Workspace (default)"
                } else {
                    "Same as terminal"
                }
            );
            assert_eq!(choices[0].1, None);
            let yolo = choices
                .iter()
                .find(|(_, mode, _)| mode.is_some_and(Access::bypasses_permissions))
                .expect("YOLO preset must be offered");
            match runtime {
                Runtime::Claude => assert_eq!(yolo.2.claude_start, Some(Access::BypassPermissions)),
                Runtime::Codex => assert_eq!(yolo.2.codex_start, Some(Access::Yolo)),
                Runtime::Antigravity => assert_eq!(yolo.2.antigravity_start, Some(Access::Yolo)),
                Runtime::OpenCode => assert_eq!(yolo.2.opencode_start, Some(Access::Yolo)),
                Runtime::Oxa => assert_eq!(yolo.2.oxa_start, Some(Access::Yolo)),
            }
        }
    }
}
