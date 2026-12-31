//! Desktop-owned display and input preferences.
use super::rail::{Activity, SearchField};
use super::{Page, Preferences};
use crate::appearance::Palette;
use crate::appearance::Step;
use gpui::{prelude::*, *};
use ox_desk_core::desktop_behavior::{self, Outcome, Snapshot};
pub use ox_desk_core::desktop_behavior::{Behavior, ThemeSource, WorkerApprovals};
use ox_desk_core::runtime::{Access, Runtime};
pub struct Active(pub Behavior);
impl Global for Active {}
impl std::ops::Deref for Active {
    type Target = Behavior;
    fn deref(&self) -> &Behavior {
        &self.0
    }
}
/// "Same as terminal" plus every native preset of `runtime`, as start-mode choices.
fn start_choices(runtime: Runtime, b: Behavior) -> Vec<(&'static str, Behavior)> {
    let with = |start: Option<Access>| match runtime {
        Runtime::Oxa => Behavior {
            oxa_start: start,
            ..b
        },
        Runtime::OpenCode => Behavior {
            opencode_start: start,
            ..b
        },
        Runtime::Claude => Behavior {
            claude_start: start,
            ..b
        },
        Runtime::Codex => Behavior {
            codex_start: start,
            ..b
        },
        Runtime::Antigravity => Behavior {
            antigravity_start: start,
            ..b
        },
    };
    let default = if runtime == Runtime::Oxa {
        "Workspace (default)"
    } else {
        "Same as terminal"
    };
    std::iter::once((default, with(None)))
        .chain(
            Access::choices(runtime)
                .iter()
                .filter(|&&mode| {
                    // OpenCode's own default is what "Same as terminal" already keeps.
                    !(runtime == Runtime::OpenCode && mode == Access::Default)
                })
                .map(|&mode| {
                    let label = match mode {
                        Access::Default => "Ask before edits",
                        other => other.label(),
                    };
                    (label, with(Some(mode)))
                }),
        )
        .collect()
}
impl Preferences {
    pub(super) fn refresh_remote_behavior(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self.link.remote().cloned() else {
            return;
        };
        self.remote_behavior = None;
        let read = cx.background_spawn(async move {
            host.settings(serde_json::json!({"action":"read_behavior"}))
                .and_then(|v| Ok(serde_json::from_value::<Snapshot>(v)?.behavior))
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |view, cx| {
            let result = read.await;
            let _ = view.update(cx, |s, cx| {
                s.remote_behavior = Some(result);
                cx.notify();
            });
        })
        .detach();
    }
    fn preference_choices(
        &self,
        label: &'static str,
        options: &[(&'static str, Behavior)],
        current: Behavior,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        self.preference_choices_on(None, label, options, current, p, cx)
    }

    /// The choices of the host Settings is open on: its page reads
    /// [`Self::host_behavior`] and writes them back there.
    pub(super) fn host_choices(
        &self,
        label: &'static str,
        options: &[(&'static str, Behavior)],
        current: Behavior,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let host = self.link.remote().cloned();
        self.preference_choices_on(host, label, options, current, p, cx)
    }

    /// The preferences the host uses, or what to show until they are read.
    pub(super) fn host_behavior(
        &self,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Result<Behavior, AnyElement> {
        if self.link.remote().is_none() {
            return Ok(cx.global::<Active>().0);
        }
        match &self.remote_behavior {
            Some(Ok(behavior)) => Ok(*behavior),
            None => Err(crate::kit::small(p, "Loading host preferences…").into_any_element()),
            Some(Err(error)) => Err(crate::kit::col()
                .gap_2()
                .items_start()
                .child(
                    div()
                        .text_size(p.text(Step::Ui))
                        .text_color(rgb(p.error))
                        .child(format!("Could not read host preferences: {error}")),
                )
                .child(crate::kit::button(
                    p,
                    "retry-remote-behavior",
                    "Retry",
                    false,
                    !self.saving,
                    cx.listener(|s, _, _, cx| s.refresh_remote_behavior(cx)),
                ))
                .into_any_element()),
        }
    }
    pub(super) fn preference_choices_on(
        &self,
        host: Option<crate::platform::hosts::SavedHost>,
        label: &'static str,
        options: &[(&'static str, Behavior)],
        current: Behavior,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut controls = div().flex().gap_1().flex_wrap();
        for &(caption, next) in options {
            let target = host.clone();
            controls = controls.child(super::rail::segmented_button(
                p,
                SharedString::from(format!("{label}:{caption}")),
                caption,
                next == current,
                !self.saving,
                cx.listener(move |s, _, _, cx| {
                    s.save_behavior_on(target.clone(), current, next, cx)
                }),
            ));
        }
        super::layout::field(p, label, controls)
    }
    pub(super) fn save_behavior(
        &mut self,
        current: Behavior,
        next: Behavior,
        cx: &mut Context<Self>,
    ) {
        self.save_behavior_on(None, current, next, cx);
    }
    pub(super) fn save_behavior_on(
        &mut self,
        host: Option<crate::platform::hosts::SavedHost>,
        current: Behavior,
        next: Behavior,
        cx: &mut Context<Self>,
    ) {
        if current == next || self.saving {
            return;
        }
        let page = self.page;
        self.begin(Activity::Saving, page, cx);
        let remote = host.is_some();
        let location = match self.page {
            Page::NewThreads => "Desktop → Settings → New threads → Save agent preferences",
            Page::Sessions => "Desktop → Settings → Sessions → Save preferences",
            Page::About => "Desktop → Settings → Updates & about → Save update choice",
            _ => "Desktop → Settings → Appearance & input → Save preferences",
        };
        let write = cx.background_spawn(async move {
            let revision = desktop_behavior::revision(current);
            let outcome = match host {
                Some(host) => serde_json::from_value(host.settings(serde_json::json!({
                    "action":"save_behavior", "revision":revision, "behavior":next
                }))?)?,
                None => desktop_behavior::write(&revision, next)?,
            };
            match outcome {
                Outcome::Applied => Ok(()),
                Outcome::ChangedOnDisk { .. } => Err(std::io::Error::other(
                    "Preferences changed on another device. Review the current setting.",
                )),
            }
        });
        cx.spawn(async move |view, cx| {
            let result = write.await;
            let _ = view.update(cx, |s, cx| {
                s.saving = false;
                match result {
                    Ok(()) if remote => {
                        s.remote_behavior = Some(Ok(next));
                        s.saved = true;
                        cx.notify();
                    }
                    Ok(()) => {
                        cx.set_global(Active(next));
                        crate::appearance::refresh(cx);
                        crate::sky::reload(cx);
                        s.saved = true;
                        cx.notify();
                    }
                    Err(e) => {
                        let message = format!("Could not save preference: {e}");
                        if remote {
                            s.refresh_remote_behavior(cx);
                            s.report(page, Err(message), "", cx);
                        } else {
                            s.report_local_error(page, message, location, cx);
                        }
                    }
                }
            });
        })
        .detach();
    }
    /// How each agent starts on this host, below the host's own choice.
    pub(super) fn agent_starts(&self, p: Palette, b: Behavior, cx: &mut Context<Self>) -> Div {
        crate::kit::col()
            .gap_3()
            .child(self.host_choices(
                "New Claude sessions",
                &start_choices(Runtime::Claude, b),
                b,
                p,
                cx,
            ))
            .child(self.host_choices(
                "New Codex sessions",
                &start_choices(Runtime::Codex, b),
                b,
                p,
                cx,
            ))
            .child(self.host_choices(
                "New Antigravity sessions",
                &start_choices(Runtime::Antigravity, b),
                b,
                p,
                cx,
            ))
            .child(self.host_choices(
                "New OpenCode sessions",
                &start_choices(Runtime::OpenCode, b),
                b,
                p,
                cx,
            ))
            .child(self.host_choices(
                "New Oxa sessions",
                &start_choices(Runtime::Oxa, b),
                b,
                p,
                cx,
            ))
            .child(
                div()
                    .text_size(p.text(Step::Meta))
                    .text_color(rgb(p.muted))
                    .child("Same as terminal uses the agent’s own permissions. A mode you pick in the composer applies to that one session. Workers and handoffs inherit a session’s mode only when OX set it, so choose one here for sessions you want to inherit from."),
            )
    }

    /// Who answers the requests of this host's workers.
    pub(super) fn worker_requests(&self, p: Palette, b: Behavior, cx: &mut Context<Self>) -> Div {
        crate::kit::col()
            .gap_3()
            .child(self.host_choices(
                "Worker requests",
                &[
                    (
                        "Parent agent answers",
                        Behavior {
                            worker_approvals: WorkerApprovals::Parent,
                            ..b
                        },
                    ),
                    (
                        "I answer",
                        Behavior {
                            worker_approvals: WorkerApprovals::Operator,
                            ..b
                        },
                    ),
                ],
                b,
                p,
                cx,
            ))
            .child(
                div()
                    .text_size(p.text(Step::Meta))
                    .text_color(rgb(p.muted))
                    .child("A parent agent answers its workers' questions, and approves their actions when its own mode runs without asking you (Auto, Auto-review or YOLO). Read-only workers and mode changes always ask you. You can still answer any request yourself."),
            )
    }
    pub(super) fn notification_page(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        use crate::app::notifications::Settings;
        use gpui_component::switch::Switch;
        use ox_desk_core::host_protocol::NotificationKind;

        let current = *cx.default_global::<Settings>();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .text_size(p.text(Step::Ui))
                    .text_color(rgb(p.muted))
                    .child("Alerts from connected hosts appear on this computer when OX is in the background."),
            )
            .child(
                Switch::new("desktop-alerts-enabled")
                    .label("Receive desktop notifications")
                    .checked(current.enabled)
                    .color(rgb(p.accent))
                    .on_change(cx.listener(|s, checked: &bool, _, cx| {
                        let mut settings = *cx.default_global::<Settings>();
                        settings.enabled = *checked;
                        s.save_notifications(settings, cx);
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .border_t_1()
                    .border_color(rgb(p.line))
                    .pt_4()
                    .children([
                        ("desktop-alert-approval", "Approval needed", NotificationKind::Approval),
                        ("desktop-alert-question", "Question asked", NotificationKind::Question),
                        ("desktop-alert-finished", "Turn done", NotificationKind::Finished),
                        ("desktop-alert-failed", "Failed", NotificationKind::Failed),
                    ].into_iter().map(|(id, label, kind)| {
                        Switch::new(id)
                            .label(label)
                            .checked(current.selected(kind))
                            .color(rgb(p.accent))
                            .on_change(cx.listener(move |s, checked: &bool, _, cx| {
                                let mut settings = *cx.default_global::<Settings>();
                                settings.set(kind, *checked);
                                s.save_notifications(settings, cx);
                            }))
                    }))
                    .child(
                        Switch::new("desktop-alert-goal")
                            .label("Goal reached")
                            .checked(current.goal)
                            .color(rgb(p.accent))
                            .on_change(cx.listener(|s, checked: &bool, _, cx| {
                                let mut settings = *cx.default_global::<Settings>();
                                settings.goal = *checked;
                                s.save_notifications(settings, cx);
                            })),
                    )
                    .child(
                        div()
                            .text_size(p.text(Step::Meta))
                            .text_color(rgb(p.muted))
                            .child("When Codex completes a goal and a turn together, OX sends one alert."),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .border_t_1()
                    .border_color(rgb(p.line))
                    .pt_4()
                    .child(
                        Switch::new("desktop-alert-titles")
                            .label("Include thread titles")
                            .checked(current.titles)
                            .color(rgb(p.accent))
                            .on_change(cx.listener(|s, checked: &bool, _, cx| {
                                let mut settings = *cx.default_global::<Settings>();
                                settings.titles = *checked;
                                s.save_notifications(settings, cx);
                            })),
                    )
                    .child(
                        div()
                            .text_size(p.text(Step::Meta))
                            .text_color(rgb(p.muted))
                            .child("Titles may appear on your lock screen."),
                    )
                    .child(
                        Switch::new("desktop-alert-details")
                            .label("Include request and result details")
                            .checked(current.details)
                            .color(rgb(p.accent))
                            .on_change(cx.listener(|s, checked: &bool, _, cx| {
                                let mut settings = *cx.default_global::<Settings>();
                                settings.details = *checked;
                                s.save_notifications(settings, cx);
                            })),
                    )
                    .child(
                        div()
                            .text_size(p.text(Step::Meta))
                            .text_color(rgb(p.muted))
                            .child("Commands, questions, errors and replies may appear on your lock screen."),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .border_t_1()
                    .border_color(rgb(p.line))
                    .pt_4()
                    .child(
                        Switch::new("desktop-alert-actions")
                            .label("Allow once or deny from the notification")
                            .checked(current.actions)
                            .color(rgb(p.accent))
                            .on_change(cx.listener(|s, checked: &bool, _, cx| {
                                let mut settings = *cx.default_global::<Settings>();
                                settings.actions = *checked;
                                s.save_notifications(settings, cx);
                            })),
                    )
                    .child(
                        div()
                            .text_size(p.text(Step::Meta))
                            .text_color(rgb(p.muted))
                            .child("Buttons appear only for requests that offer exactly “allow once” and “deny”."),
                    ),
            )
    }
    /// Start a save that leaves the one background slot free.
    pub(super) fn begin_side_save(&mut self, page: Page, cx: &mut Context<Self>) {
        self.side_saves += 1;
        self.saved = false;
        self.notices.clear(page);
        cx.notify();
    }
    fn save_notifications(
        &mut self,
        next: crate::app::notifications::Settings,
        cx: &mut Context<Self>,
    ) {
        if self.notifications_persisted.is_none() {
            self.notifications_persisted =
                Some(*cx.default_global::<crate::app::notifications::Settings>());
        }
        next.apply(cx);
        self.notifications_save_seq = self.notifications_save_seq.wrapping_add(1);
        let seq = self.notifications_save_seq;
        self.begin_side_save(Page::Notifications, cx);
        let reply = crate::workspace_state::save_notifications_async(next);
        cx.spawn(async move |this, cx| {
            let result = reply.recv_async().await.unwrap_or_else(|_| {
                Err(std::io::Error::other(
                    "Desktop state writer stopped before saving notification preferences",
                ))
            });
            let _ = this.update(cx, |s, cx| {
                s.side_saves -= 1;
                cx.notify();
                match result {
                    Ok(()) => {
                        s.notifications_persisted = Some(next);
                        if s.notifications_save_seq == seq {
                            s.saved = true;
                        }
                    }
                    Err(e) if s.notifications_save_seq == seq => {
                        if let Some(persisted) = s.notifications_persisted {
                            persisted.apply(cx);
                        }
                        s.report_local_error(
                            Page::Notifications,
                            e.to_string(),
                            "Desktop → Settings → Notifications → Save preferences",
                            cx,
                        );
                    }
                    Err(_) => {}
                }
            });
        })
        .detach();
    }
    pub(super) fn behavior_page(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let b = cx.global::<Active>().0;
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(self.target(
                p,
                SearchField::SendMessages,
                self.preference_choices(
                    "Send messages",
                    &[
                        (
                            "Ctrl/Cmd+Enter sends · Enter for newline",
                            Behavior {
                                enter_sends: false,
                                ..b
                            },
                        ),
                        (
                            "Enter sends · Shift+Enter for newline (default)",
                            Behavior {
                                enter_sends: true,
                                ..b
                            },
                        ),
                    ],
                    b,
                    p,
                    cx,
                ),
            ))
            .child(self.target(
                p,
                SearchField::DuringTurn,
                self.preference_choices(
                    "During a turn",
                    &[
                        (
                            "Steer now",
                            Behavior {
                                queue_next: false,
                                ..b
                            },
                        ),
                        (
                            "Queue next",
                            Behavior {
                                queue_next: true,
                                ..b
                            },
                        ),
                    ],
                    b,
                    p,
                    cx,
                ),
            ))
            .child(
                self.target(
                    p,
                    SearchField::SharedRewind,
                    crate::kit::col()
                        .gap_1()
                        .child(self.preference_choices(
                            "Allow rewind in shared checkouts",
                            &[
                                (
                                    "Off",
                                    Behavior {
                                        allow_shared_checkout_rewind: false,
                                        ..b
                                    },
                                ),
                                (
                                    "On",
                                    Behavior {
                                        allow_shared_checkout_rewind: true,
                                        ..b
                                    },
                                ),
                            ],
                            b,
                            p,
                            cx,
                        ))
                        .child(crate::kit::small(
                            p,
                            "Restoring files can overwrite changes from other active sessions.",
                        )),
                ),
            )
            .when(cfg!(target_os = "macos"), |view| {
                view.child(self.target(
                    p,
                    SearchField::OptionKey,
                    self.preference_choices(
                        "Terminal Option key",
                        &[
                            (
                                "Compose text",
                                Behavior {
                                    terminal_option_as_alt: false,
                                    ..b
                                },
                            ),
                            (
                                "Send Alt",
                                Behavior {
                                    terminal_option_as_alt: true,
                                    ..b
                                },
                            ),
                        ],
                        b,
                        p,
                        cx,
                    ),
                ))
            })
            .child(self.target(
                p,
                SearchField::MultilinePaste,
                self.preference_choices(
                    "Unbracketed multiline paste",
                    &[
                        (
                            "Paste immediately",
                            Behavior {
                                terminal_confirm_multiline_paste: false,
                                ..b
                            },
                        ),
                        (
                            "Confirm paste",
                            Behavior {
                                terminal_confirm_multiline_paste: true,
                                ..b
                            },
                        ),
                    ],
                    b,
                    p,
                    cx,
                ),
            ))
            .child(self.target(
                p,
                SearchField::WorktreeRemoval,
                self.worktree_removal(p, cx),
            ))
            .child(self.target(
                p,
                SearchField::ExternalEditor,
                self.external_editor_section(p, cx),
            ))
            .child(self.target(
                p,
                SearchField::Theme,
                self.preference_choices(
                    "Theme",
                    &[
                        (
                            "Follow system",
                            Behavior {
                                theme: ThemeSource::System,
                                ..b
                            },
                        ),
                        (
                            "OX Arcade light",
                            Behavior {
                                theme: ThemeSource::Light,
                                ..b
                            },
                        ),
                        (
                            "OX Arcade dark",
                            Behavior {
                                theme: ThemeSource::Dark,
                                ..b
                            },
                        ),
                    ],
                    b,
                    p,
                    cx,
                ),
            ))
            .child(self.target(
                p,
                SearchField::Font,
                self.preference_choices(
                    "Text size",
                    &[
                        ("Small", Behavior { font_size: 14, ..b }),
                        ("Default", Behavior { font_size: 16, ..b }),
                        ("Large", Behavior { font_size: 18, ..b }),
                        ("Extra large", Behavior { font_size: 20, ..b }),
                    ],
                    b,
                    p,
                    cx,
                ),
            ))
            .child(self.target(
                p,
                SearchField::Motion,
                self.preference_choices(
                    "Animation",
                    &[
                        (
                            "Follow system",
                            Behavior {
                                reduce_motion: false,
                                ..b
                            },
                        ),
                        (
                            "Reduce motion",
                            Behavior {
                                reduce_motion: true,
                                ..b
                            },
                        ),
                    ],
                    b,
                    p,
                    cx,
                ),
            ))
            .child(self.target(p, SearchField::AllHosts, self.overview_section(p, cx)))
            .child(super::layout::section(p, "Weather on this desktop"))
            .child(self.target(
                p,
                SearchField::Weather,
                self.preference_choices(
                    "Live weather (MET Norway)",
                    &[
                        (
                            "Use timezone",
                            Behavior {
                                live_weather: true,
                                weather_coordinates: None,
                                ..b
                            },
                        ),
                        (
                            "Weather off",
                            Behavior {
                                live_weather: false,
                                weather_coordinates: None,
                                ..b
                            },
                        ),
                    ],
                    b,
                    p,
                    cx,
                ),
            ))
            .child(super::layout::field(
                p,
                "Weather coordinates",
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .min_w(px(180.))
                            .max_w_full()
                            .flex_grow_1()
                            .child(gpui_component::input::Input::new(&self.weather_coordinates)),
                    )
                    .child(crate::kit::button(
                        p,
                        "save-weather-location",
                        "Use coordinates",
                        false,
                        !self.saving,
                        cx.listener(move |s, _, _, cx| s.manual_location(b, cx)),
                    ))
                    .child(crate::kit::button(
                        p,
                        "locate-weather",
                        "Use my location",
                        false,
                        !self.saving,
                        cx.listener(move |s, _, _, cx| s.locate_weather(b, cx)),
                    )),
            ))
            .child(
                div()
                    .text_size(p.text(Step::Meta))
                    .text_color(rgb(p.muted))
                    .child(match b.weather_coordinates {
                        Some([lat, lon]) if b.live_weather => format!(
                            "Forecast at {:.2}, {:.2} from MET Norway.",
                            f64::from(lat) / 100.,
                            f64::from(lon) / 100.
                        ),
                        _ => {
                            "MET Norway receives city-level coordinates when weather is on.".into()
                        }
                    }),
            )
    }

    /// The sidebar's All hosts overview on this device.
    fn overview_section(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        use crate::app::overview::{self, Settings};
        use gpui_component::switch::Switch;
        let current = cx.default_global::<Settings>().clone();
        let hosts = self
            .workspace
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .map(|ws| ws.read(cx).overview_hosts(cx))
            .unwrap_or_default();
        // Each choice edits only its own field, applied to the choices as
        // they are when it is pressed, not as they were drawn.
        type Edit = std::rc::Rc<dyn Fn(&mut Settings)>;
        let choices = |label: &'static str,
                       options: Vec<(SharedString, bool, Edit)>,
                       cx: &mut Context<Self>| {
            let mut controls = div().flex().gap_1().flex_wrap();
            for (caption, selected, edit) in options {
                controls = controls.child(super::rail::segmented_button(
                    p,
                    SharedString::from(format!("overview:{label}:{caption}")),
                    caption,
                    selected,
                    true,
                    cx.listener(move |s, _, _, cx| {
                        let edit = edit.clone();
                        s.save_overview(move |settings| edit(settings), cx)
                    }),
                ));
            }
            super::layout::field(p, label, controls)
        };
        let scope = choices(
            "Sidebar",
            [("This host", false), ("All hosts", true)]
                .into_iter()
                .map(|(caption, all_hosts)| {
                    let edit: Edit = std::rc::Rc::new(move |settings: &mut Settings| {
                        settings.all_hosts = all_hosts
                    });
                    (caption.into(), current.all_hosts == all_hosts, edit)
                })
                .collect(),
            cx,
        );
        let window = choices(
            "Recent threads from the last",
            overview::idle_windows()
                .map(|(secs, caption)| {
                    let edit: Edit = std::rc::Rc::new(move |settings: &mut Settings| {
                        settings.limits.idle_window_secs = secs
                    });
                    (
                        caption.into(),
                        current.limits.idle_window_secs == secs,
                        edit,
                    )
                })
                .collect(),
            cx,
        );
        let rows = choices(
            "Recent threads per host",
            overview::idle_rows()
                .map(|(rows, caption)| {
                    let edit: Edit = std::rc::Rc::new(move |settings: &mut Settings| {
                        settings.limits.idle_per_host = rows
                    });
                    (caption.into(), current.limits.idle_per_host == rows, edit)
                })
                .collect(),
            cx,
        );
        // The hosts as listed, by key: Up and Down move one of them among
        // these, so a host the saved order did not name stays where it is.
        let shown: std::rc::Rc<Vec<String>> = std::rc::Rc::new(
            hosts
                .iter()
                .map(|(host, _)| overview::key(host).to_owned())
                .collect(),
        );
        let movable = shown.len() > 1;
        let mut included = div().flex().flex_col().gap_2();
        if shown.is_empty() {
            included = included.child(crate::kit::small(
                p,
                "No hosts yet. Pair one in Settings → Hosts.",
            ));
        }
        for (index, (host, name)) in hosts.into_iter().enumerate() {
            let key = overview::key(&host).to_owned();
            let switch = Switch::new(SharedString::from(format!("overview-host:{key}")))
                .label(name.clone())
                .checked(current.includes(&host))
                .color(rgb(p.accent))
                .on_change(cx.listener({
                    let key = key.clone();
                    move |s, checked: &bool, _, cx| {
                        let (key, checked) = (key.clone(), *checked);
                        s.save_overview(
                            move |settings| {
                                if checked {
                                    settings.excluded.remove(&key);
                                } else {
                                    settings.excluded.insert(key);
                                }
                            },
                            cx,
                        )
                    }
                }));
            let mut line = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .child(div().flex_1().min_w(px(160.)).child(switch));
            if movable {
                for (up, caption, enabled) in [
                    (true, "Up", index > 0),
                    (false, "Down", index + 1 < shown.len()),
                ] {
                    let (key, shown) = (key.clone(), shown.clone());
                    line = line.child(
                        crate::kit::toolbar_button(
                            p,
                            SharedString::from(format!("overview-host-{caption}:{key}")),
                            caption,
                            enabled,
                            cx.listener(move |s, _, _, cx| {
                                let order = ox_desk_core::overview::order::moved(&shown, &key, up);
                                s.save_overview(move |settings| settings.order = order, cx)
                            }),
                        )
                        .when(!enabled, |button| button.opacity(0.55))
                        .tooltip(format!("Move {name} {}", caption.to_lowercase())),
                    );
                }
            }
            included = included.child(line);
        }
        if movable {
            included = included.child(
                div()
                    .text_size(p.text(Step::Meta))
                    .text_color(rgb(p.muted))
                    .child(
                        "Up and Down set the order of your hosts in every host list on this device.",
                    ),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(super::layout::section(p, "All hosts overview"))
            .child(
                div()
                    .text_size(p.text(Step::Meta))
                    .text_color(rgb(p.muted))
                    .child(format!(
                        "On this device, the sidebar can list what needs you, what is live and recent threads from every paired host. {}.",
                        current.summary()
                    )),
            )
            .child(scope)
            .child(super::layout::field(p, "Hosts included", included))
            .child(window)
            .child(rows)
    }

    fn save_overview(
        &mut self,
        edit: impl FnOnce(&mut crate::app::overview::Settings) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.overview_save_seq = self.overview_save_seq.wrapping_add(1);
        let seq = self.overview_save_seq;
        self.begin_side_save(Page::Behavior, cx);
        let write = crate::app::overview::change(cx, edit);
        cx.spawn(async move |this, cx| {
            let result = write.await;
            let _ = this.update(cx, |s, cx| {
                s.side_saves -= 1;
                cx.notify();
                if s.overview_save_seq != seq {
                    return;
                }
                match result {
                    Ok(()) => s.saved = true,
                    Err(e) => s.report_local_error(
                        Page::Behavior,
                        format!("Could not save the All hosts overview: {e}"),
                        "Desktop → Settings → Appearance & input → All hosts overview",
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    fn external_editor_section(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        use crate::platform::ide::ExternalEditor;
        let current = crate::app::ide::current(cx).editor;
        let choices = ExternalEditor::choices().iter().copied().map(|editor| {
            crate::kit::choice_button(
                p,
                SharedString::from(format!("external-editor-{}", editor.label())),
                editor.label(),
                current == editor,
                true,
                cx.listener(move |s, _, _, cx| {
                    s.save_ide(move |settings| settings.editor = editor, cx);
                }),
            )
        });
        super::layout::field(
            p,
            "External editor",
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().flex().flex_wrap().gap_2().children(choices))
                .child(
                    div()
                        .text_size(p.text(Step::Meta))
                        .text_color(rgb(p.muted))
                        .child("Opens local files at exact line and column, and paired remote files over SSH when a Remote SSH alias is set under Settings → Hosts."),
                ),
        )
    }

    fn save_ide(
        &mut self,
        edit: impl FnOnce(&mut crate::app::ide::Settings) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.ide_save_seq = self.ide_save_seq.wrapping_add(1);
        let seq = self.ide_save_seq;
        self.begin_side_save(Page::Behavior, cx);
        let write = crate::app::ide::change(cx, edit);
        cx.spawn(async move |this, cx| {
            let result = write.await;
            let _ = this.update(cx, |s, cx| {
                s.side_saves -= 1;
                cx.notify();
                if s.ide_save_seq != seq {
                    return;
                }
                match result {
                    Ok(()) => s.saved = true,
                    Err(e) => s.report_local_error(
                        Page::Behavior,
                        format!("Could not save external editor setting: {e}"),
                        "Desktop → Settings → Appearance & input → External editor",
                        cx,
                    ),
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::Behavior;

    #[test]
    fn enter_sends_by_default_and_saved_newline_preference_wins() {
        assert!(Behavior::default().enter_sends);
        assert!(serde_json::from_str::<Behavior>("{}").unwrap().enter_sends);
        assert!(
            !serde_json::from_str::<Behavior>(r#"{"enter_sends":false}"#)
                .unwrap()
                .enter_sends
        );
    }
}
