//! What the agent is doing, as a pixel-art arcade scene. The scenes, their acts and the
//! simulations behind them live in `ox_desk_core::activity`, shared with OX Desktop so both
//! platforms show the same animation. This module keeps the phone's finale and header logic.

#[allow(unused_imports)]
pub(crate) use ox_desk_core::activity::{GRID, Ink, Scene, Stage, seed};
use ox_desk_core::{
    host_protocol::{SessionOutcome, SessionResult},
    store::Store,
    transcript::Row,
};

/// The one-shot finale a turn earns when it leaves the active slot. `previous`
/// and `current` are the active turn ids of the same selected thread, so
/// switching conversations does not play a finale.
#[allow(dead_code)]
pub(crate) fn finale(
    previous: Option<&str>,
    current: Option<&str>,
    result: Option<&SessionResult>,
) -> Option<Scene> {
    let result =
        result.filter(|result| current.is_none() && previous == Some(result.turn.as_str()))?;
    Some(match result.outcome {
        SessionOutcome::Completed => Scene::Done,
        SessionOutcome::Failed => Scene::GameOver,
        SessionOutcome::Stopped => Scene::Stopped,
    })
}

/// The conversation's one-shot finale across renders.
///
/// A new finale always gets a fresh seed so the runner replays its one-shot
/// even when the previous finale used the same scene, and a thread switch
/// discards both the remembered turn and the finale.
#[derive(Default)]
pub(crate) struct FinaleState {
    last: Option<(String, String)>,
    playing: Option<(String, Scene)>,
    seed: u64,
}

impl FinaleState {
    /// Observe one render of `thread` and return the finale to show, with its
    /// seed. `motion` is the in-app Reduce Motion answer (`Palette::motion`):
    /// the transition is recorded but no finale animation starts without it.
    pub(crate) fn observe(
        &mut self,
        thread: &str,
        current: Option<&str>,
        result: Option<&SessionResult>,
        motion: bool,
    ) -> Option<(Scene, u64)> {
        if self.last.as_ref().is_some_and(|(id, _)| id != thread) {
            self.last = None;
            self.playing = None;
        }
        if self.playing.as_ref().is_some_and(|(id, _)| id != thread) {
            self.playing = None;
        }
        let previous = self
            .last
            .as_ref()
            .filter(|(id, _)| id == thread)
            .map(|(_, turn)| turn.as_str());
        if previous != current {
            let next = finale(previous, current, result);
            // The replica can render the idle timeline before it has the
            // result for this turn. Keep waiting for the matching result.
            if current.is_none() && motion && next.is_none() {
                return self.shown();
            }
            match next {
                Some(scene) if motion => {
                    self.seed = self.seed.wrapping_add(1);
                    if self.seed == 0 {
                        self.seed = 1;
                    }
                    self.playing = Some((thread.to_owned(), scene));
                }
                _ => self.playing = None,
            }
            self.last = current.map(|turn| (thread.to_owned(), turn.to_owned()));
        }
        self.shown()
    }

    /// The finale already playing, with the seed it started with.
    pub(crate) fn shown(&self) -> Option<(Scene, u64)> {
        self.playing.as_ref().map(|(_, scene)| (*scene, self.seed))
    }

    /// Play `scene` for the finale that just started, now that the transcript has been read for
    /// what the turn finished.
    pub(crate) fn celebrate(&mut self, scene: Scene) {
        if let Some((_, playing)) = &mut self.playing {
            *playing = scene;
        }
    }

    /// Drop the finale without forgetting the last turn seen on the thread.
    pub(crate) fn clear(&mut self) {
        self.playing = None;
    }
}

/// Older hosts may send only the transcript error or interruption flag.
#[allow(dead_code)]
pub(crate) fn turn_ended(last_result: Option<&SessionResult>, transcript_ended: bool) -> bool {
    match last_result {
        Some(result) => result.outcome != SessionOutcome::Completed,
        None => transcript_ended,
    }
}

/// The one-word state shown in the compressed conversation header.
#[allow(dead_code)]
pub(crate) fn status_label(has_ask: bool, active: bool, ended: bool) -> &'static str {
    if has_ask {
        "NEEDS YOU"
    } else if active {
        "LIVE"
    } else if ended {
        "ENDED"
    } else {
        "IDLE"
    }
}

/// Choose the live arcade scene and stable seed for an open conversation thread.
#[allow(dead_code)]
pub(crate) fn live_for_thread(store: &Store, id: &str) -> Option<(Scene, u64)> {
    if store
        .asks()
        .iter()
        .any(|ask| ask.thread.as_deref() == Some(id))
    {
        return Some((Scene::Waiting, 0));
    }
    let transcript = store.transcript(id)?;
    if transcript.is_loading() {
        return Some((Scene::Loading, 0));
    }
    let active = transcript.active_turn()?;
    let tail = transcript
        .len()
        .checked_sub(1)
        .and_then(|i| transcript.row(i));
    let key = match tail {
        Some(Row::Message(key)) => Some(key),
        Some(Row::Tools(group)) => group.back(),
        None => None,
    };
    let item = key
        .filter(|key| key.turn == active)
        .and_then(|key| transcript.entry(key));
    Some((
        Scene::for_item(item.map(|entry| &entry.item)),
        seed(id, active),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(turn: &str, outcome: SessionOutcome) -> SessionResult {
        SessionResult {
            turn: turn.to_owned(),
            completed_at: 1,
            outcome,
        }
    }

    #[test]
    fn a_repeat_finale_starts_a_fresh_one_shot() {
        let mut state = FinaleState::default();
        assert_eq!(state.observe("A", Some("t1"), None, true), None);
        let (scene, first_seed) = state
            .observe(
                "A",
                None,
                Some(&result("t1", SessionOutcome::Completed)),
                true,
            )
            .expect("a finished turn plays Done");
        assert_eq!(scene, Scene::Done);
        // A new turn, then another Done: the same scene must still restart.
        assert_eq!(state.observe("A", Some("t2"), None, true), None);
        let (scene, second_seed) = state
            .observe(
                "A",
                None,
                Some(&result("t2", SessionOutcome::Completed)),
                true,
            )
            .expect("the second finished turn plays Done too");
        assert_eq!(scene, Scene::Done);
        assert_ne!(first_seed, second_seed, "a repeat finale needs a new seed");
    }

    #[test]
    fn a_recovered_turn_waits_for_its_own_result() {
        let mut state = FinaleState::default();
        let failed = result("first", SessionOutcome::Failed);
        let recovered = result("second", SessionOutcome::Completed);
        assert_eq!(state.observe("A", Some("first"), None, true), None);
        assert_eq!(
            state
                .observe("A", None, Some(&failed), true)
                .map(|(scene, _)| scene),
            Some(Scene::GameOver)
        );
        assert_eq!(
            state.observe("A", Some("second"), Some(&failed), true),
            None
        );
        assert_eq!(state.observe("A", None, Some(&failed), true), None);
        assert_eq!(
            state
                .observe("A", None, Some(&recovered), true)
                .map(|(scene, _)| scene),
            Some(Scene::Done)
        );
    }

    #[test]
    fn switching_threads_clears_the_finale_and_never_replays_it() {
        let mut state = FinaleState::default();
        let completed = result("t1", SessionOutcome::Completed);
        assert_eq!(state.observe("A", Some("t1"), None, true), None);
        assert_eq!(
            state
                .observe("A", None, Some(&completed), true)
                .map(|(s, _)| s),
            Some(Scene::Done)
        );
        // Switching to B, whose turn already finished, shows nothing for A.
        assert_eq!(state.observe("B", None, Some(&completed), true), None);
        assert_eq!(state.shown(), None);
        // And switching back to A does not resurrect A's old finale.
        assert_eq!(state.observe("A", None, Some(&completed), true), None);
    }

    #[test]
    fn reduce_motion_records_the_transition_without_playing_it() {
        let mut state = FinaleState::default();
        let stopped = result("t1", SessionOutcome::Stopped);
        assert_eq!(state.observe("A", Some("t1"), None, false), None);
        assert_eq!(state.observe("A", None, Some(&stopped), false), None);
        assert_eq!(state.shown(), None);
        // Motion coming back does not replay an old transition.
        assert_eq!(state.observe("A", None, Some(&stopped), true), None);
    }

    #[test]
    fn clear_drops_only_the_playing_finale() {
        let mut state = FinaleState::default();
        state.observe("A", Some("t1"), None, true);
        let completed = result("t1", SessionOutcome::Completed);
        assert!(state.observe("A", None, Some(&completed), true).is_some());
        state.clear();
        assert_eq!(state.shown(), None);
    }

    #[test]
    fn what_a_turn_finished_stays_on_screen_until_its_finale_ends() {
        let mut state = FinaleState::default();
        let completed = result("t1", SessionOutcome::Completed);
        state.observe("A", Some("t1"), None, true);
        let (_, seed) = state.observe("A", None, Some(&completed), true).unwrap();
        state.celebrate(Scene::Cleared);
        let playing = Some((Scene::Cleared, seed));
        assert_eq!(state.observe("A", None, Some(&completed), true), playing);
        state.clear();
        state.celebrate(Scene::Cleared);
        assert_eq!(state.shown(), None);
    }

    #[test]
    fn a_finished_turn_plays_one_finale_scene() {
        for (outcome, scene) in [
            (SessionOutcome::Completed, Scene::Done),
            (SessionOutcome::Failed, Scene::GameOver),
            (SessionOutcome::Stopped, Scene::Stopped),
        ] {
            assert_eq!(
                finale(Some("turn-1"), None, Some(&result("turn-1", outcome))),
                Some(scene)
            );
        }
        // Still running, just started, or another conversation: no finale.
        let completed = result("turn-1", SessionOutcome::Completed);
        assert_eq!(
            finale(Some("turn-1"), Some("turn-1"), Some(&completed)),
            None
        );
        assert_eq!(finale(None, None, Some(&completed)), None);
        assert_eq!(
            finale(Some("turn-1"), Some("turn-2"), Some(&completed)),
            None
        );
        assert_eq!(Scene::Done.label(), "Done · HIGH SCORE");
        assert_eq!(Scene::GameOver.label(), "GAME OVER · turn failed");
        assert!(Scene::Done.one_shot().is_some());
        assert!(Scene::GameOver.one_shot().is_some());
        assert!(Scene::Stopped.one_shot().is_some());
    }

    #[test]
    fn conversation_status_prefers_the_waiting_approval() {
        assert_eq!(status_label(true, true, false), "NEEDS YOU");
        assert_eq!(status_label(false, true, false), "LIVE");
        assert_eq!(status_label(false, false, true), "ENDED");
        assert_eq!(status_label(false, false, false), "IDLE");
    }

    #[test]
    fn header_recovers_after_a_successful_turn_with_a_retained_error() {
        let failed = result("first", SessionOutcome::Failed);
        let recovered = result("second", SessionOutcome::Completed);
        assert!(turn_ended(Some(&failed), true));
        assert_eq!(
            status_label(false, false, turn_ended(Some(&recovered), true)),
            "IDLE"
        );
        assert!(turn_ended(
            Some(&result("third", SessionOutcome::Stopped)),
            false
        ));
        assert!(turn_ended(None, true));
        assert!(!turn_ended(None, false));
    }
}
