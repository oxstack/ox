//! Host behavior choice builders shared between `host_details::policy` and
//! host-side unit tests so every behavior round-trip is verified on Linux.

use ox_desk_core::{
    desktop_behavior::{Behavior, WorkerApprovals},
    host_policy::HostPolicy,
    modes::Level,
    runtime::{Access, Runtime},
};

/// "Same as terminal" plus every native preset of `runtime`, matching Desktop's
/// `Settings › Accounts › Agents` per-harness start-mode controls.
pub(crate) fn agent_start_choices(
    runtime: Runtime,
    b: Behavior,
) -> Vec<(&'static str, Option<Access>, Behavior)> {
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
    std::iter::once((default, None, with(None)))
        .chain(
            Access::choices(runtime)
                .iter()
                .filter(|&&mode| !(runtime == Runtime::OpenCode && mode == Access::Default))
                .map(|&mode| {
                    let label = match mode {
                        Access::Default => "Ask before edits",
                        other => other.label(),
                    };
                    (label, Some(mode), with(Some(mode)))
                }),
        )
        .collect()
}

/// The starting mode to show once the host answered, or did not. A failed read
/// leaves the last answer. A failed save may have changed the host, so nothing
/// is claimed until the next read.
pub(crate) fn policy_after(
    shown: Option<HostPolicy>,
    answer: Option<HostPolicy>,
    saving: bool,
) -> Option<HostPolicy> {
    answer.or(if saving { None } else { shown })
}

/// Who answers the approvals and questions of a worker an agent started,
/// matching Desktop's `Settings › Accounts › Agents › Worker requests`.
pub(crate) fn worker_request_choices(b: Behavior) -> [(&'static str, Behavior); 2] {
    [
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
    ]
}

/// Host idle session reaper timeout choices, matching Desktop's
/// `Settings › Appearance & input › End idle sessions`.
pub(crate) fn idle_minutes_choices(b: Behavior) -> [(&'static str, Behavior); 3] {
    [
        (
            "30 min",
            Behavior {
                idle_minutes: 30,
                ..b
            },
        ),
        (
            "2 h",
            Behavior {
                idle_minutes: 120,
                ..b
            },
        ),
        (
            "Never",
            Behavior {
                idle_minutes: 0,
                ..b
            },
        ),
    ]
}

/// The Agents & sessions row: how new sessions start and when idle ones end.
/// `None` until the host reported at least one of them.
pub(crate) fn sessions_summary(
    policy: Option<HostPolicy>,
    behavior: Option<Behavior>,
) -> Option<String> {
    let start = match policy {
        // Without the host's own policy the per-agent choices may not apply.
        None => None,
        Some(HostPolicy::FollowInterface) => behavior.map(|b| {
            let chosen = [
                b.claude_start,
                b.codex_start,
                b.antigravity_start,
                b.opencode_start,
                b.oxa_start,
            ];
            if chosen.iter().all(Option::is_none) {
                "Same as terminal"
            } else {
                "Set per agent"
            }
        }),
        Some(policy) => Some(policy.label().trim_start_matches("Default: ")),
    };
    let idle = behavior.map(|b| match b.idle_minutes {
        0 => "idle never ends".to_owned(),
        minutes if minutes % 60 == 0 => format!("idle {} h", minutes / 60),
        minutes => format!("idle {minutes} min"),
    });
    match (start, idle) {
        (Some(start), Some(idle)) => Some(format!("{start} · {idle}")),
        (Some(start), None) => Some(start.to_owned()),
        (None, idle) => idle,
    }
}

/// Host automatic session naming choices, matching Desktop's
/// `Settings › Appearance & input › Automatic session titles`.
pub(crate) fn automatic_titles_choices(b: Behavior) -> [(&'static str, Behavior); 2] {
    [
        (
            "Generate after first turn",
            Behavior {
                automatic_titles: true,
                ..b
            },
        ),
        (
            "Manual only",
            Behavior {
                automatic_titles: false,
                ..b
            },
        ),
    ]
}

/// Permission ceiling for workers launched from terminal sessions on this host,
/// matching Desktop's `Terminal worker permission ceiling`.
pub(crate) fn terminal_worker_ceiling_choices(b: Behavior) -> [(&'static str, Level, Behavior); 4] {
    Level::ALL.map(|level| {
        (
            level.name(),
            level,
            Behavior {
                terminal_worker_ceiling: level,
                ..b
            },
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::desktop_behavior;

    #[test]
    fn a_failed_read_keeps_the_starting_mode_and_a_failed_save_does_not() {
        let shown = Some(HostPolicy::AlwaysYolo);
        let read = Some(HostPolicy::FollowInterface);
        assert_eq!(policy_after(shown, read, false), read);
        assert_eq!(policy_after(shown, None, false), shown);
        assert_eq!(policy_after(shown, None, true), None);
    }

    #[test]
    fn the_sessions_summary_names_the_start_that_applies() {
        let base = Behavior::default();
        let follow = Some(HostPolicy::FollowInterface);
        let summary = |policy, behavior| sessions_summary(policy, behavior);
        assert_eq!(
            summary(follow, Some(base)).as_deref(),
            Some("Same as terminal · idle 30 min")
        );
        let chosen = Behavior {
            codex_start: Some(Access::Yolo),
            idle_minutes: 120,
            ..base
        };
        assert_eq!(
            summary(follow, Some(chosen)).as_deref(),
            Some("Set per agent · idle 2 h")
        );
        // A fixed host policy starts new sessions whatever the agents say.
        assert_eq!(
            summary(
                Some(HostPolicy::AlwaysRead),
                Some(Behavior {
                    idle_minutes: 0,
                    ..chosen
                })
            )
            .as_deref(),
            Some("Read · idle never ends")
        );
        assert_eq!(summary(None, Some(chosen)).as_deref(), Some("idle 2 h"));
        assert_eq!(summary(None, None), None);
    }

    #[test]
    fn idle_minutes_choices_round_trip_without_altering_other_fields() {
        let base = Behavior {
            automatic_titles: false,
            terminal_worker_ceiling: Level::Write,
            ..Behavior::default()
        };
        let choices = idle_minutes_choices(base);
        assert_eq!(
            choices.iter().map(|(label, _)| *label).collect::<Vec<_>>(),
            ["30 min", "2 h", "Never"]
        );
        for (expected, (_, next)) in [30_u64, 120, 0].into_iter().zip(choices) {
            assert_eq!(next.idle_minutes, expected);
            assert_eq!(
                Behavior {
                    idle_minutes: base.idle_minutes,
                    ..next
                },
                base
            );
            let encoded = serde_json::to_value(next).unwrap();
            let decoded: Behavior = serde_json::from_value(encoded).unwrap();
            assert_eq!(decoded, next);
            assert_eq!(
                desktop_behavior::revision(decoded),
                desktop_behavior::revision(next)
            );
        }
    }

    #[test]
    fn automatic_titles_choices_round_trip_without_altering_other_fields() {
        let base = Behavior {
            idle_minutes: 120,
            ..Behavior::default()
        };
        let [(_, auto), (_, manual)] = automatic_titles_choices(base);
        assert!(auto.automatic_titles);
        assert!(!manual.automatic_titles);
        assert_ne!(
            desktop_behavior::revision(auto),
            desktop_behavior::revision(manual)
        );
        assert_eq!(
            Behavior {
                automatic_titles: base.automatic_titles,
                ..manual
            },
            base
        );
        let decoded: Behavior =
            serde_json::from_value(serde_json::to_value(manual).unwrap()).unwrap();
        assert_eq!(decoded, manual);
    }

    #[test]
    fn terminal_worker_ceiling_choices_cover_all_levels_and_round_trip() {
        let base = Behavior {
            idle_minutes: 0,
            automatic_titles: false,
            ..Behavior::default()
        };
        let choices = terminal_worker_ceiling_choices(base);
        assert_eq!(choices.len(), Level::ALL.len());
        for (expected_level, (label, level, next)) in Level::ALL.into_iter().zip(choices) {
            assert_eq!(level, expected_level);
            assert_eq!(label, expected_level.name());
            assert_eq!(next.terminal_worker_ceiling, expected_level);
            assert_eq!(
                Behavior {
                    terminal_worker_ceiling: base.terminal_worker_ceiling,
                    ..next
                },
                base
            );
            let decoded: Behavior =
                serde_json::from_value(serde_json::to_value(next).unwrap()).unwrap();
            assert_eq!(decoded, next);
        }
    }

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
