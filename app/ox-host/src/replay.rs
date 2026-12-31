use crate::transport::Packet;
use ox_desk_core::host_protocol::{Cursor, Scope, supports_route};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// Measured on a working host (2026-12-10): all scopes together published 577 KiB and
/// 54 frames a minute, so this lasts about 14 minutes. A longer ring would rarely
/// help: a resume is sent the snapshot instead whenever that is smaller, and one busy
/// scope's deltas outgrow its snapshot (3.8-8.8 MB measured, a few hundred KB once
/// snapshots carry only the transcript tail) within minutes.
const RING_BYTES: usize = 8 * 1024 * 1024;
const RING_FRAMES: usize = 4096;
/// While idle, release old replay frames above `IDLE_SOFT_BYTES` after 5 minutes,
/// and all frames older than 10 minutes, so 8 MiB is not pinned forever in RAM.
const IDLE_SOFT_BYTES: usize = 512 * 1024;
const IDLE_SOFT_AGE: Duration = Duration::from_secs(5 * 60);
const IDLE_HARD_AGE: Duration = Duration::from_secs(10 * 60);

struct ReplayFrame {
    seq: u64,
    at: Instant,
    scope: Scope,
    modern: Packet,
    /// Pre-projected frame for clients that did not declare `secret_request`.
    legacy_without_secret: Option<Packet>,
}

impl ReplayFrame {
    fn byte_len(&self) -> usize {
        self.modern.len() + self.legacy_without_secret.as_ref().map_or(0, |p| p.len())
    }
}

pub(crate) struct Replay {
    pub(crate) cursor: Cursor,
    floor: u64,
    bytes: usize,
    frames: VecDeque<ReplayFrame>,
}
impl Replay {
    pub(crate) fn new(seq: u64, epoch: String) -> Self {
        Self {
            cursor: Cursor { epoch, seq },
            floor: seq,
            bytes: 0,
            frames: Default::default(),
        }
    }
    #[cfg(test)]
    pub(crate) fn append(&mut self, scope: Scope, packet: Packet) {
        self.append_at(scope, packet, Instant::now());
    }
    pub(crate) fn append_with_legacy(
        &mut self,
        scope: Scope,
        modern: Packet,
        legacy_without_secret: Option<Packet>,
    ) {
        self.append_with_legacy_at(scope, modern, legacy_without_secret, Instant::now());
    }
    #[cfg(test)]
    pub(crate) fn append_at(&mut self, scope: Scope, packet: Packet, at: Instant) {
        self.append_with_legacy_at(scope, packet, None, at);
    }
    pub(crate) fn append_with_legacy_at(
        &mut self,
        scope: Scope,
        modern: Packet,
        legacy_without_secret: Option<Packet>,
        at: Instant,
    ) {
        let entry = ReplayFrame {
            seq: self.cursor.seq,
            at,
            scope,
            modern,
            legacy_without_secret,
        };
        self.bytes += entry.byte_len();
        self.frames.push_back(entry);
        while self.bytes > RING_BYTES || self.frames.len() > RING_FRAMES {
            let evicted = self.frames.pop_front().expect("nonempty replay");
            self.floor = evicted.seq;
            self.bytes -= evicted.byte_len();
        }
    }
    /// Drop stale frames during idle maintenance so the ring does not hold
    /// megabytes of old serialized deltas permanently in memory.
    pub(crate) fn prune_idle(&mut self, now: Instant) -> usize {
        let mut dropped = 0usize;
        while let Some(front) = self.frames.front() {
            let age = now.saturating_duration_since(front.at);
            let expired =
                age >= IDLE_HARD_AGE || (self.bytes > IDLE_SOFT_BYTES && age >= IDLE_SOFT_AGE);
            if !expired {
                break;
            }
            let evicted = self.frames.pop_front().expect("nonempty replay");
            self.floor = evicted.seq;
            self.bytes -= evicted.byte_len();
            dropped += 1;
        }
        if self.frames.is_empty() && self.frames.capacity() > 64 {
            self.frames.shrink_to_fit();
        }
        dropped
    }
    pub(crate) fn after<'a>(
        &'a self,
        scope: Option<&'a Scope>,
        cursor: &Cursor,
        version: u32,
        supports_secret_request: bool,
    ) -> Option<impl Iterator<Item = Packet> + 'a> {
        if cursor.epoch != self.cursor.epoch
            || cursor.seq < self.floor
            || cursor.seq > self.cursor.seq
        {
            return None;
        }
        let seq = cursor.seq;
        let wanted = move |frame: &&ReplayFrame| {
            frame.seq > seq
                && match scope {
                    Some(wanted) => wanted == &frame.scope,
                    None => true,
                }
                && supports_route(version, &frame.scope.route)
        };
        Some(self.frames.iter().filter(wanted).map(move |frame| {
            if supports_secret_request {
                frame.modern.clone()
            } else {
                frame
                    .legacy_without_secret
                    .as_ref()
                    .unwrap_or(&frame.modern)
                    .clone()
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::runtime::Route;
    fn scope(name: &str) -> Scope {
        Scope {
            project: name.into(),
            route: Route::CODEX_SUBSCRIPTION,
        }
    }
    #[test]
    fn scopes_resume_without_duplication_and_expired_cursors_require_a_new_snapshot() {
        let a = scope("/a");
        let b = scope("/b");
        let mut replay = Replay::new(40, "boot-1".into());
        let start = replay.cursor.clone();
        for (scope, value) in [(&a, 10), (&b, 20), (&a, 30)] {
            replay.cursor.seq += 1;
            replay.append(scope.clone(), vec![value].into());
        }
        assert_eq!(
            replay
                .after(Some(&a), &start, 1, true)
                .unwrap()
                .map(|b| b[0])
                .collect::<Vec<_>>(),
            [10, 30]
        );
        assert_eq!(
            replay
                .after(
                    None,
                    &Cursor {
                        epoch: "boot-1".into(),
                        seq: 42
                    },
                    1,
                    true,
                )
                .unwrap()
                .map(|b| b[0])
                .collect::<Vec<_>>(),
            [30]
        );
        assert_eq!(
            replay.after(None, &replay.cursor, 1, true).unwrap().count(),
            0
        );
        assert!(
            replay
                .after(
                    None,
                    &Cursor {
                        epoch: "boot-2".into(),
                        seq: 40
                    },
                    1,
                    true,
                )
                .is_none()
        );
        for _ in 0..4097 {
            replay.cursor.seq += 1;
            replay.append(a.clone(), vec![1].into());
        }
        assert!(replay.after(None, &start, 1, true).is_none());
    }

    #[test]
    fn v1_replay_omits_antigravity_without_losing_later_frames() {
        use ox_desk_core::runtime::Runtime;
        let mut replay = Replay::new(0, "boot".into());
        let start = replay.cursor.clone();
        let codex = scope("/project");
        let antigravity = Scope {
            project: codex.project.clone(),
            route: Runtime::Antigravity.route(None),
        };
        for (scope, marker) in [(antigravity, 1), (codex, 2)] {
            replay.cursor.seq += 1;
            replay.append(scope, vec![marker].into());
        }
        let markers = |version| {
            replay
                .after(None, &start, version, true)
                .unwrap()
                .map(|packet| packet[0])
                .collect::<Vec<_>>()
        };
        assert_eq!(markers(1), [2]);
        assert_eq!(markers(2), [1, 2]);
    }

    #[test]
    fn prune_idle_expires_old_frames_and_advances_floor() {
        let a = scope("/a");
        let mut replay = Replay::new(0, "boot".into());
        let start = replay.cursor.clone();
        let t0 = Instant::now();
        replay.cursor.seq += 1;
        replay.append_at(a.clone(), vec![1; 600 * 1024].into(), t0);
        replay.cursor.seq += 1;
        replay.append_at(a.clone(), vec![2; 16].into(), t0 + Duration::from_secs(240));

        // At +5m: first frame is 5m old and ring > 512 KiB -> pruned; second frame is 1m old -> kept.
        assert_eq!(replay.prune_idle(t0 + Duration::from_secs(300)), 1);
        assert!(replay.after(Some(&a), &start, 1, true).is_none());
        assert_eq!(
            replay
                .after(
                    Some(&a),
                    &Cursor {
                        epoch: "boot".into(),
                        seq: 1
                    },
                    1,
                    true,
                )
                .unwrap()
                .count(),
            1
        );

        // At +15m: second frame is > 10m old -> pruned completely.
        assert_eq!(replay.prune_idle(t0 + Duration::from_secs(900)), 1);
        assert_eq!(replay.bytes, 0);
    }
}
