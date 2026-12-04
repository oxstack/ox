//! Rotation helpers for the phone's small queues.
//!
//! Kept apart from the views so the wrap-around rule can be tested on the host.

/// The index after `current`, wrapping to the start, that `eligible` accepts.
///
/// The current item is never returned, even when nothing else is eligible.
pub(crate) fn next_index(
    len: usize,
    current: usize,
    eligible: impl Fn(usize) -> bool,
) -> Option<usize> {
    (1..len)
        .map(|offset| (current + offset) % len)
        .find(|&index| eligible(index))
}

#[cfg(test)]
mod tests {
    use super::next_index;

    #[test]
    fn three_waiting_threads_cycle_through_all_of_them() {
        // [A, B, C]: Next waiting from A is B, from B is C, from C wraps to A.
        assert_eq!(next_index(3, 0, |_| true), Some(1));
        assert_eq!(next_index(3, 1, |_| true), Some(2));
        assert_eq!(next_index(3, 2, |_| true), Some(0));
    }

    #[test]
    fn the_rotation_skips_an_ask_on_the_same_thread() {
        // Two asks on A's thread, then B: from A's first ask, B is still next.
        let threads = ["A", "A", "B"];
        let next = |current: usize| {
            next_index(threads.len(), current, |index| {
                threads[index] != threads[current]
            })
        };
        assert_eq!(next(0), Some(2));
        assert_eq!(next(1), Some(2));
        assert_eq!(next(2), Some(0));
    }

    #[test]
    fn a_lone_ask_has_no_next() {
        assert_eq!(next_index(1, 0, |_| true), None);
    }
}
