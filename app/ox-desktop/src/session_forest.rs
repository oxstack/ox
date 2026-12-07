//! Project a filtered session list with its structural ancestors.
use std::{collections::HashMap, hash::Hash};

/// A fallback parent is safe only when that runtime ID has one candidate on its host.
pub(crate) fn record_candidate<K: Eq + Hash, V: PartialEq>(
    candidates: &mut HashMap<K, Option<V>>,
    key: K,
    value: V,
) {
    use std::collections::hash_map::Entry;
    match candidates.entry(key) {
        Entry::Occupied(mut slot) => {
            if slot.get().as_ref() != Some(&value) {
                slot.insert(None);
            }
        }
        Entry::Vacant(slot) => {
            slot.insert(Some(value));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub index: usize,
    pub root: usize,
    pub parent: Option<usize>,
    pub depth: usize,
    pub detached: bool,
    pub first_match: usize,
}

/// Input order determines sibling order and the rank of the first matching row
/// in each branch. Parent rows can be included solely as navigation context.
pub(crate) fn project<K: Eq + Hash>(rows: &[(K, Option<K>, bool, bool)]) -> Vec<Row> {
    let by_key: HashMap<_, _> = rows.iter().enumerate().map(|(i, r)| (&r.0, i)).collect();
    let mut parents: Vec<_> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| {
            r.1.as_ref()
                .and_then(|key| by_key.get(key).copied())
                .filter(|p| *p != i)
        })
        .collect();
    // Break malformed cycles so their workers remain discoverable.
    let mut visited = vec![None; rows.len()];
    for start in 0..rows.len() {
        let mut at = start;
        while visited[at].is_none() {
            visited[at] = Some(start);
            let Some(parent) = parents[at] else { break };
            if visited[parent] == Some(start) {
                parents[at] = None;
                break;
            }
            at = parent;
        }
    }
    let mut kept = vec![false; rows.len()];
    let mut priority = vec![usize::MAX; rows.len()];
    for (i, (_, _, _, matched)) in rows.iter().enumerate() {
        if !matched {
            continue;
        }
        let mut at = i;
        while !kept[at] {
            kept[at] = true;
            priority[at] = i;
            let Some(parent) = parents[at] else { break };
            at = parent;
        }
    }
    let mut roots = Vec::new();
    let mut children = vec![Vec::new(); rows.len()];
    for (i, kept) in kept.into_iter().enumerate() {
        if kept {
            if let Some(parent) = parents[i] {
                children[parent].push(i);
            } else {
                roots.push(i);
            }
        }
    }
    roots.sort_by_key(|&i| (rows[i].2, priority[i]));
    let mut output = Vec::new();
    for root in roots {
        let detached = rows[root].2;
        let mut stack = vec![(root, usize::from(detached))];
        while let Some((index, depth)) = stack.pop() {
            output.push(Row {
                index,
                root,
                parent: parents[index],
                depth,
                detached,
                first_match: priority[root],
            });
            stack.extend(
                children[index]
                    .iter()
                    .rev()
                    .map(|&child| (child, depth + 1)),
            );
        }
    }
    output
}

#[cfg(test)]
pub(crate) fn worker_runtimes() -> impl Iterator<Item = ox_desk_core::runtime::Runtime> {
    ox_desk_core::runtime::Runtime::ALL
        .into_iter()
        .filter(|runtime| runtime.supports_workers())
}

#[cfg(test)]
pub(crate) fn worker_stamp(
    parent: ox_desk_core::runtime::Runtime,
    child: ox_desk_core::runtime::Runtime,
) -> ox_desk_core::origin::Origin {
    use ox_desk_core::runtime::Runtime;
    // The host advertises OpenCode only with an enrolled OX API model.
    let route = |runtime: Runtime| {
        runtime.route((runtime == Runtime::OpenCode).then(|| "fixture/local".into()))
    };
    serde_json::from_value(serde_json::json!({
        "parent": {
            "runtime": parent, "session": "lead", "project": "/repo",
            "scope": {"project": "/repo", "route": route(parent)}
        },
        "relation": "worker", "launch": "harness-matrix", "by_operator": false,
        "runtime": child, "route": route(child), "mode": "session",
        "job_id": 1, "requested": "read", "ceiling": "read", "source": null
    }))
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_only_matching_branches_and_keeps_detached_workers_discoverable() {
        let rows = [
            ("child", Some("worker"), true, true),
            ("peer", Some("lead"), true, false),
            ("worker", Some("lead"), true, false),
            ("lead", None, false, false),
            ("orphan", Some("missing"), true, true),
            ("cycle", Some("cycle"), true, true),
        ];
        let actual: Vec<_> = project(&rows)
            .into_iter()
            .map(|row| (rows[row.index].0, row.depth, row.detached))
            .collect();
        assert_eq!(
            actual,
            [
                ("lead", 0, false),
                ("worker", 1, false),
                ("child", 2, false),
                ("orphan", 1, true),
                ("cycle", 1, true),
            ]
        );
    }
}
