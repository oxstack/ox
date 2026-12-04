use crate::transport::Packet;
use ox_desk_core::host_protocol::{Cursor, INCREMENTAL_TIMELINE_VERSION, Scope, supports_route};
use std::collections::VecDeque;

pub(crate) struct Replay {
    pub(crate) cursor: Cursor,
    floor: u64,
    bytes: usize,
    /// Sequence, scope, frame, and whether the frame holds a change that only a
    /// client with incremental timelines can apply.
    frames: VecDeque<(u64, Scope, Packet, bool)>,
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
    pub(crate) fn append(&mut self, scope: Scope, packet: Packet, incremental: bool) {
        self.bytes += packet.len();
        self.frames
            .push_back((self.cursor.seq, scope, packet, incremental));
        while self.bytes > 8 * 1024 * 1024 || self.frames.len() > 4096 {
            let (seq, _, data, _) = self.frames.pop_front().expect("nonempty replay");
            self.floor = seq;
            self.bytes -= data.len();
        }
    }
    pub(crate) fn after<'a>(
        &'a self,
        scope: Option<&'a Scope>,
        cursor: &Cursor,
        version: u32,
    ) -> Option<impl Iterator<Item = Packet> + 'a> {
        if cursor.epoch != self.cursor.epoch
            || cursor.seq < self.floor
            || cursor.seq > self.cursor.seq
        {
            return None;
        }
        let seq = cursor.seq;
        let wanted = move |(i, s, _, _): &&(u64, Scope, Packet, bool)| {
            *i > seq
                && match scope {
                    Some(wanted) => wanted == s,
                    None => s.route.runtime != ox_desk_core::runtime::Runtime::OpenCode,
                }
                && supports_route(version, &s.route)
        };
        // The frames are kept as the newest clients read them. An older client
        // that missed one it cannot apply starts from a snapshot instead.
        if version < INCREMENTAL_TIMELINE_VERSION
            && self.frames.iter().filter(wanted).any(|frame| frame.3)
        {
            return None;
        }
        Some(
            self.frames
                .iter()
                .filter(wanted)
                .map(|frame| frame.2.clone()),
        )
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
            replay.append(scope.clone(), vec![value].into(), false);
        }
        assert_eq!(
            replay
                .after(Some(&a), &start, 1)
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
                )
                .unwrap()
                .map(|b| b[0])
                .collect::<Vec<_>>(),
            [30]
        );
        assert_eq!(replay.after(None, &replay.cursor, 1).unwrap().count(), 0);
        assert!(
            replay
                .after(
                    None,
                    &Cursor {
                        epoch: "boot-2".into(),
                        seq: 40
                    },
                    1,
                )
                .is_none()
        );
        for _ in 0..4097 {
            replay.cursor.seq += 1;
            replay.append(a.clone(), vec![1].into(), false);
        }
        assert!(replay.after(None, &start, 1).is_none());
    }

    #[test]
    fn an_older_client_that_missed_an_incremental_frame_starts_from_a_snapshot() {
        let (a, b) = (scope("/a"), scope("/b"));
        let mut replay = Replay::new(0, "boot".into());
        let start = replay.cursor.clone();
        for (scope, marker, incremental) in [(&a, 1, false), (&b, 2, true), (&a, 3, false)] {
            replay.cursor.seq += 1;
            replay.append(scope.clone(), vec![marker].into(), incremental);
        }
        let markers = |scope: Option<&Scope>, cursor: &Cursor, version| {
            replay
                .after(scope, cursor, version)
                .map(|frames| frames.map(|packet| packet[0]).collect::<Vec<_>>())
        };
        let newest = INCREMENTAL_TIMELINE_VERSION;
        assert_eq!(markers(None, &start, newest), Some(vec![1, 2, 3]));
        assert_eq!(markers(None, &start, newest - 1), None);
        // Only a frame the client would be sent counts.
        assert_eq!(markers(Some(&a), &start, newest - 1), Some(vec![1, 3]));
        let seen = Cursor {
            epoch: "boot".into(),
            seq: start.seq + 2,
        };
        assert_eq!(markers(None, &seen, newest - 1), Some(vec![3]));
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
            replay.append(scope, vec![marker].into(), false);
        }
        let markers = |version| {
            replay
                .after(None, &start, version)
                .unwrap()
                .map(|packet| packet[0])
                .collect::<Vec<_>>()
        };
        assert_eq!(markers(1), [2]);
        assert_eq!(markers(2), [1, 2]);
    }
}
