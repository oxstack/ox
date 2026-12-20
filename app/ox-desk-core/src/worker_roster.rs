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
/// A status update must not move a worker or its host while the list is open.
pub fn by_host(workers: &mut [LinkedWorkerSummary]) -> Vec<&[LinkedWorkerSummary]> {
    workers.sort_by(|a, b| a.host.cmp(&b.host).then_with(|| a.job.cmp(&b.job)));
    let mut groups: Vec<_> = workers.chunk_by(|a, b| a.host == b.host).collect();
    groups.sort_by_cached_key(|group| group[0].name.to_lowercase());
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
    fn linked_worker_order_is_stable_when_approvals_move_between_hosts() {
        let active = [
            worker("b", "running", 5),
            worker("a", "waiting_for_operator", 3),
            worker("a", "running", 1),
            worker("c", "running", 4),
            worker("b", "running", 2),
            worker("d", "running", 6),
        ];
        let mut roster: Vec<_> = (7..407)
            .map(|job| worker(["a", "b", "c", "d"][job as usize % 4], "completed", job))
            .chain(active)
            .collect();
        for waiting in [3, 5, 2, 4, 1, 6] {
            roster.reverse();
            for worker in roster
                .iter_mut()
                .filter(|worker| linked_active(&worker.status))
            {
                worker.status = if worker.job == waiting {
                    "waiting_for_operator"
                } else {
                    "running"
                }
                .into();
            }
            let mut workers: Vec<_> = roster
                .iter()
                .filter(|worker| linked_active(&worker.status))
                .cloned()
                .collect();
            let groups: Vec<Vec<_>> = by_host(&mut workers)
                .into_iter()
                .map(|group| group.iter().map(|w| w.job).collect())
                .collect();
            assert_eq!(groups, [vec![1, 3], vec![2, 5], vec![4], vec![6]]);
        }
    }
}
