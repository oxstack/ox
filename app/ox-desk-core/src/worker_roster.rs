//! The lead's current work and its history share the same membership.
//! Timestamps and list position say nothing about whether a job is active.
use crate::origin::LinkedWorkerSummary;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Counts {
    pub active: usize,
    pub history: usize,
}

impl Counts {
    pub fn from_activity(states: impl Iterator<Item = bool>) -> Self {
        let mut counts = Counts::default();
        for active in states {
            if active {
                counts.active += 1;
            } else {
                counts.history += 1;
            }
        }
        counts
    }

    pub fn total(self) -> usize {
        self.active + self.history
    }

    pub fn label(self) -> String {
        if self.active == 0 {
            "Worker history".to_owned()
        } else {
            format!("Workers · {}", self.active)
        }
    }
}

/// Unknown states remain available in History, without claiming they are live.
pub fn linked_active(status: &str) -> bool {
    matches!(
        status,
        "waiting_for_operator" | "preparing" | "starting" | "running" | "returning_result"
    )
}

/// Group by the worker host's identity. Aliases and titles can collide.
/// Keep the host's job order within each state.
pub fn by_host(workers: &mut [LinkedWorkerSummary]) -> Vec<&[LinkedWorkerSummary]> {
    workers.sort_by_cached_key(|worker| {
        (worker.host.clone(), worker.status != "waiting_for_operator")
    });
    let mut groups: Vec<_> = workers.chunk_by(|a, b| a.host == b.host).collect();
    groups.sort_by_cached_key(|group| {
        (
            group[0].status != "waiting_for_operator",
            group[0].name.to_lowercase(),
        )
    });
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Route;

    fn worker(host: &str, status: &str, job: u64) -> LinkedWorkerSummary {
        LinkedWorkerSummary {
            job,
            host: host.to_owned(),
            name: "Air".into(),
            title: Some("Test the build".into()),
            route: Route::CODEX_SUBSCRIPTION,
            status: status.to_owned(),
            ceiling: None,
            actual_model: None,
            target: None,
            phone_target: None,
        }
    }

    #[test]
    fn completed_work_never_inflates_the_leads_active_count() {
        let states = [
            "preparing",
            "starting",
            "running",
            "waiting_for_operator",
            "returning_result",
            "running",
        ]
        .into_iter()
        .map(linked_active)
        .chain([true, true])
        .chain(std::iter::repeat_n(linked_active("completed"), 114));
        let counts = Counts::from_activity(states);
        assert_eq!(
            counts,
            Counts {
                active: 8,
                history: 114
            }
        );
        assert_eq!(counts.total(), 122);
        assert_eq!(counts.label(), "Workers · 8");
        let past = Counts::from_activity(
            [
                "completed",
                "interrupted",
                "declined",
                "detached",
                "failed",
                "cancelled",
                "unknown",
            ]
            .into_iter()
            .map(linked_active),
        );
        assert_eq!(past.active, 0);
        assert_eq!(past.history, 7);
        assert_eq!(past.label(), "Worker history");
    }

    #[test]
    fn matching_host_names_do_not_mix_sessions_and_waiting_workers_come_first() {
        let mut workers = [
            worker("a", "running", 1),
            worker("b", "running", 2),
            worker("a", "waiting_for_operator", 3),
            worker("a", "running", 4),
        ];
        let groups = by_host(&mut workers);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].len(), 3);
        assert_eq!(workers.map(|w| w.job), [3, 1, 4, 2]);
    }
}
