//! What this host does with sessions: when idle ones end, their titles, what
//! terminal workers may do, and the read-only facts about workers.
use super::Preferences;
use super::rail::SearchField;
use crate::appearance::{Palette, Step};
use gpui::{prelude::*, *};
use ox_desk_core::{desktop_behavior::Behavior, modes::Level};

/// Minutes an unused session lasts, and whether `OX_HOST_IDLE_MINUTES` supplied
/// it instead of the saved choice. Zero turns the reaper off.
pub(super) fn idle_timeout(setting: Option<&str>, configured: u64) -> (u64, bool) {
    match setting.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(minutes) => (minutes, true),
        None => (configured, false),
    }
}

pub(super) fn idle_text(minutes: u64) -> String {
    match minutes {
        0 => "Never (the idle reaper is off)".to_owned(),
        m if m % 60 == 0 => format!("{} h", m / 60),
        m => format!("{m} min"),
    }
}

fn on_path(program: &str, path: Option<&std::ffi::OsStr>) -> bool {
    path.is_some_and(|path| {
        std::env::split_paths(path)
            .any(|dir| std::fs::metadata(dir.join(program)).is_ok_and(|meta| meta.is_file()))
    })
}

/// Names of the sandbox tools that are missing from `PATH`.
pub(super) fn missing_sandbox_tools(path: Option<&std::ffi::OsStr>) -> Vec<&'static str> {
    ["bwrap", "socat"]
        .into_iter()
        .filter(|tool| !on_path(tool, path))
        .collect()
}

/// A positive limit as the host reads it; unset, zero or unparsable means none.
pub(super) fn worker_limit(setting: Option<&str>) -> Option<u64> {
    setting
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
}

pub(super) fn limits_text(minutes: Option<u64>, per_parent: Option<u64>) -> String {
    if minutes.is_none() && per_parent.is_none() {
        return "none (set OX_WORKER_MAX_MINUTES / OX_WORKER_MAX_PER_PARENT to add one)".to_owned();
    }
    let minutes = minutes.map_or("no time limit".to_owned(), |m| format!("{m} min each"));
    let count = per_parent.map_or("no count limit".to_owned(), |c| format!("{c} per session"));
    format!("{minutes}, {count}")
}

pub(super) fn sandbox_text(missing: &[&str]) -> String {
    if missing.is_empty() {
        "Ready.".to_owned()
    } else {
        format!(
            "Not available: {} not found. Write workers still run commands, unsandboxed, as Claude Code does in a terminal.",
            missing.join(" and ")
        )
    }
}

impl Preferences {
    pub(super) fn refresh_sandbox_tools(&mut self, cx: &mut Context<Self>) {
        if self.link.remote().is_some() {
            return;
        }
        if cfg!(target_os = "macos") {
            self.missing_sandbox_tools = Some(Vec::new());
            return;
        }
        let path = std::env::var_os("PATH");
        let probe = cx.background_spawn(async move { missing_sandbox_tools(path.as_deref()) });
        self.sandbox_probe_task = Some(cx.spawn(async move |this, cx| {
            let missing = probe.await;
            let _ = this.update(cx, |s, cx| {
                s.missing_sandbox_tools = Some(missing);
                s.sandbox_probe_task = None;
                cx.notify();
            });
        }));
    }

    pub(super) fn sessions_page(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let view = crate::kit::col().gap_4();
        let view = match self.host_behavior(p, cx) {
            Ok(behavior) => view.child(self.session_choices(p, behavior, cx)),
            Err(waiting) => view.child(waiting),
        };
        view.child(super::layout::section(p, "Workers"))
            .child(self.worker_facts(p))
    }

    fn session_choices(&self, p: Palette, b: Behavior, cx: &mut Context<Self>) -> Div {
        let environment = self
            .link
            .remote()
            .is_none()
            .then(|| std::env::var("OX_HOST_IDLE_MINUTES").ok())
            .flatten();
        let (minutes, overridden) = idle_timeout(environment.as_deref(), b.idle_minutes);
        let idle = [
            ("After 30 minutes", 30),
            ("After 2 hours", 120),
            ("Never", 0),
        ];
        let custom = !idle.iter().any(|(_, minutes)| *minutes == b.idle_minutes);
        let idle = idle.map(|(label, idle_minutes)| (label, Behavior { idle_minutes, ..b }));
        crate::kit::col()
            .gap_4()
            .child(self.target(
                p,
                SearchField::IdleSessions,
                self.host_choices("End idle sessions", &idle, b, p, cx),
            ))
            .when(custom && !overridden, |view| {
                view.child(crate::kit::small(
                    p,
                    format!("Sessions end after {} now.", idle_text(minutes)),
                ))
            })
            .when(overridden, |view| {
                view.child(
                    div()
                        .text_size(p.text(Step::Ui))
                        .text_color(rgb(p.warning))
                        .child(format!(
                            "OX_HOST_IDLE_MINUTES={minutes} overrides this choice for this OX process. Unset it before starting OX to use the saved choice."
                        )),
                )
            })
            .child(crate::kit::small(
                p,
                "Sessions with a running turn, a pending approval or a worker are never ended.",
            ))
            .child(self.target(
                p,
                SearchField::SessionTitles,
                self.host_choices(
                    "Automatic session titles",
                    &[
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
                    ],
                    b,
                    p,
                    cx,
                ),
            ))
            .child(self.target(
                p,
                SearchField::WorkerCeiling,
                self.host_choices(
                    "Terminal worker permission ceiling",
                    &Level::ALL.map(|level| {
                        (
                            level.choice_label(),
                            Behavior {
                                terminal_worker_ceiling: level,
                                ..b
                            },
                        )
                    }),
                    b,
                    p,
                    cx,
                ),
            ))
    }

    fn worker_facts(&self, p: Palette) -> Div {
        if self.link.remote().is_some() {
            return crate::kit::small(
                p,
                "Worker limits (OX_WORKER_MAX_MINUTES, OX_WORKER_MAX_PER_PARENT), OX_HOST_IDLE_MINUTES and the sandbox tools (bwrap, socat) are read on that host.",
            );
        }
        // macOS has Claude Code's sandbox built in (Seatbelt); Linux probes bwrap and socat
        // asynchronously when Settings opens or navigates to Sessions.
        let missing = self.missing_sandbox_tools.as_deref();
        let sandbox_warning = missing.is_some_and(|tools| !tools.is_empty());
        let fact = |label: &'static str, value: String, warn: bool, note: &'static str| {
            super::layout::field(
                p,
                label,
                crate::kit::col()
                    .gap_1()
                    .child(
                        div()
                            .pt(px(4.))
                            .text_size(p.text(Step::Ui))
                            .text_color(rgb(if warn { p.warning } else { p.fg }))
                            .child(value),
                    )
                    .child(crate::kit::small(p, note)),
            )
        };
        crate::kit::col()
            .gap_4()
            .child(fact(
                "Worker limits",
                limits_text(
                    worker_limit(std::env::var("OX_WORKER_MAX_MINUTES").ok().as_deref()),
                    worker_limit(std::env::var("OX_WORKER_MAX_PER_PARENT").ok().as_deref()),
                ),
                false,
                "Workers may run for days. Both limits are opt-in environment variables set before starting OX.",
            ))
            .child(fact(
                "Worker sandbox",
                missing.map_or_else(|| "Checking…".to_owned(), sandbox_text),
                sandbox_warning,
                "Claude write workers run commands in Claude Code's sandbox where it can run (built in on macOS, bwrap and socat on Linux). This is a status check only.",
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        idle_text, idle_timeout, limits_text, missing_sandbox_tools, sandbox_text, worker_limit,
    };

    #[test]
    fn session_facts_read_naturally() {
        assert_eq!(idle_text(30), "30 min");
        assert_eq!(idle_text(60), "1 h");
        assert!(idle_text(0).starts_with("Never"));

        let missing = missing_sandbox_tools(Some(std::ffi::OsStr::new("/nonexistent-dir")));
        assert_eq!(missing, ["bwrap", "socat"]);
        assert!(sandbox_text(&missing).contains("bwrap and socat"));
        assert!(sandbox_text(&[]).starts_with("Ready"));
        assert_eq!(worker_limit(Some("0")), None);
        assert!(limits_text(None, None).starts_with("none"));
        assert_eq!(limits_text(Some(90), Some(2)), "90 min each, 2 per session");
    }

    #[test]
    fn idle_timeout_follows_the_saved_choice_unless_the_environment_overrides_it() {
        assert_eq!(idle_timeout(None, 30), (30, false));
        assert_eq!(idle_timeout(None, 120), (120, false));
        assert_eq!(idle_timeout(None, 0).0, 0);
        assert_eq!(idle_timeout(Some("x"), 120), (120, false));
        assert_eq!(idle_timeout(Some(" 45 "), 120), (45, true));
        assert_eq!(idle_timeout(Some("0"), 30), (0, true));
    }
}
