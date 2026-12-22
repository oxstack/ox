//! The agent's state as the Pocket Cabinet shows it, and when a change of it pauses the game.
//!
//! A replica can render the idle timeline before it has the result for that turn, so a result
//! counts only for the turn it names. Until it arrives the turn has simply ended.

use super::PauseReason;
use crate::host_protocol::{SessionOutcome, SessionResult};
use std::borrow::Cow;

/// Live agent status mirrored into the cabinet's header strip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TurnStatus {
    #[default]
    Idle,
    Running(&'static str),
    NeedsApproval,
    /// This many requests wait across the list the game was opened over.
    Waiting(usize),
    /// The turn is over and nothing says how: stopped, or its result is still on the way.
    Ended,
    Done,
    Failed,
}

impl TurnStatus {
    /// What a game paused for `paused` should now be paused for, when the status moves here
    /// from `previous`. None leaves the game as it is, so a player who chose to carry on after
    /// a turn ended is not stopped again when that turn's result arrives.
    pub fn pause_on_change(
        self,
        previous: Self,
        paused: Option<PauseReason>,
    ) -> Option<PauseReason> {
        if self == previous {
            return None;
        }
        let ended = match self {
            Self::NeedsApproval => return Some(PauseReason::NeedsApproval),
            Self::Waiting(now) => {
                let before = match previous {
                    Self::Waiting(before) => before,
                    _ => 0,
                };
                return (now > before).then_some(PauseReason::NeedsApproval);
            }
            Self::Ended => PauseReason::TurnEnded,
            Self::Done => PauseReason::TurnDone,
            Self::Failed => PauseReason::TurnFailed,
            // The request was answered somewhere else.
            Self::Idle | Self::Running(_) => {
                return (paused == Some(PauseReason::NeedsApproval)).then_some(PauseReason::Manual);
            }
        };
        match previous {
            Self::Running(_) | Self::NeedsApproval => Some(ended),
            Self::Ended if paused == Some(PauseReason::TurnEnded) => Some(ended),
            _ => None,
        }
    }

    pub fn label(self) -> Cow<'static, str> {
        match self {
            Self::Idle => "POCKET ARCADE".into(),
            Self::Running(label) => label.into(),
            Self::NeedsApproval => "NEEDS YOU · INSERT COIN".into(),
            Self::Waiting(1) => "1 NEEDS YOU".into(),
            Self::Waiting(count) => format!("{count} NEED YOU").into(),
            Self::Ended => "TURN ENDED".into(),
            Self::Done => "TURN DONE".into(),
            Self::Failed => "TURN FAILED".into(),
        }
    }
}

/// What one render knows about the thread a game was opened over.
#[derive(Clone, Copy, Debug)]
pub struct TurnView<'a> {
    pub thread: &'a str,
    /// A request on this thread waits for the user.
    pub waiting: bool,
    pub active: Option<&'a str>,
    /// What the active turn is doing.
    pub label: &'static str,
    pub result: Option<&'a SessionResult>,
    /// The transcript ends in an error. Older hosts send this and no result.
    pub error: bool,
}

/// The last turn seen running, so its own result can be told from an earlier one.
#[derive(Clone, Debug, Default)]
pub struct TurnWatch {
    last: Option<(String, String)>,
}

impl TurnWatch {
    pub fn observe(&mut self, view: TurnView<'_>) -> TurnStatus {
        if self
            .last
            .as_ref()
            .is_some_and(|(thread, _)| thread != view.thread)
        {
            self.last = None;
        }
        if let Some(turn) = view.active
            && self.last.as_ref().is_none_or(|(_, last)| last != turn)
        {
            self.last = Some((view.thread.to_owned(), turn.to_owned()));
        }
        if view.waiting {
            return TurnStatus::NeedsApproval;
        }
        if view.active.is_some() {
            return TurnStatus::Running(view.label);
        }
        match (view.result, &self.last) {
            (Some(result), Some((_, turn))) if result.turn != *turn => TurnStatus::Ended,
            (Some(result), _) => match result.outcome {
                SessionOutcome::Completed => TurnStatus::Done,
                SessionOutcome::Failed => TurnStatus::Failed,
                SessionOutcome::Stopped => TurnStatus::Ended,
            },
            (None, _) if view.error => TurnStatus::Failed,
            (None, Some(_)) => TurnStatus::Ended,
            (None, None) => TurnStatus::Idle,
        }
    }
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

    fn view<'a>(active: Option<&'a str>, result: Option<&'a SessionResult>) -> TurnView<'a> {
        TurnView {
            thread: "A",
            waiting: false,
            active,
            label: "Thinking",
            result,
            error: false,
        }
    }

    /// Play the views in order against a running game and list every pause.
    fn pauses(views: &[TurnView<'_>]) -> Vec<Option<PauseReason>> {
        let mut watch = TurnWatch::default();
        let mut status = watch.observe(views[0]);
        let mut paused = None;
        views[1..]
            .iter()
            .map(|view| {
                let next = watch.observe(*view);
                paused = next.pause_on_change(status, paused).or(paused);
                status = next;
                paused
            })
            .collect()
    }

    #[test]
    fn a_first_turn_pauses_at_once_and_names_its_result_when_it_arrives() {
        let done = result("t1", SessionOutcome::Completed);
        assert_eq!(
            pauses(&[
                view(Some("t1"), None),
                view(None, None),
                view(None, Some(&done))
            ]),
            [Some(PauseReason::TurnEnded), Some(PauseReason::TurnDone)]
        );
    }

    #[test]
    fn a_stale_failure_never_speaks_for_the_turn_that_followed_it() {
        let failed = result("t1", SessionOutcome::Failed);
        let done = result("t2", SessionOutcome::Completed);
        assert_eq!(
            pauses(&[
                view(Some("t2"), Some(&failed)),
                view(None, Some(&failed)),
                view(None, Some(&done)),
            ]),
            [Some(PauseReason::TurnEnded), Some(PauseReason::TurnDone)]
        );
    }

    #[test]
    fn a_player_who_carried_on_is_not_stopped_again_by_the_late_result() {
        assert_eq!(
            TurnStatus::Done.pause_on_change(TurnStatus::Ended, None),
            None
        );
        assert_eq!(
            TurnStatus::NeedsApproval.pause_on_change(TurnStatus::NeedsApproval, None),
            None
        );
    }

    #[test]
    fn an_older_host_without_results_still_pauses_the_game() {
        let mut failed = view(None, None);
        failed.error = true;
        assert_eq!(
            pauses(&[view(Some("t1"), None), failed]),
            [Some(PauseReason::TurnFailed)]
        );
    }

    #[test]
    fn opening_over_a_finished_turn_or_another_thread_does_not_pause() {
        let done = result("t1", SessionOutcome::Completed);
        let mut watch = TurnWatch::default();
        assert_eq!(watch.observe(view(None, Some(&done))), TurnStatus::Done);
        assert_eq!(
            TurnStatus::Done.pause_on_change(TurnStatus::Idle, None),
            None
        );
        assert_eq!(
            watch.observe(view(Some("t2"), Some(&done))),
            TurnStatus::Running("Thinking")
        );
        let mut other = view(None, None);
        other.thread = "B";
        assert_eq!(watch.observe(other), TurnStatus::Idle);
    }

    #[test]
    fn a_request_pauses_and_its_answer_elsewhere_takes_the_banner_down() {
        let mut asking = view(Some("t1"), None);
        asking.waiting = true;
        assert_eq!(
            pauses(&[view(Some("t1"), None), asking, view(Some("t1"), None)]),
            [Some(PauseReason::NeedsApproval), Some(PauseReason::Manual)]
        );
    }

    #[test]
    fn only_a_new_request_in_the_list_pauses_a_game_opened_over_it() {
        let needs = Some(PauseReason::NeedsApproval);
        use TurnStatus::{Idle, Waiting};
        assert_eq!(Waiting(1).pause_on_change(Idle, None), needs);
        assert_eq!(Waiting(2).pause_on_change(Waiting(1), None), needs);
        assert_eq!(Waiting(1).pause_on_change(Waiting(2), None), None);
        assert_eq!(
            Idle.pause_on_change(Waiting(1), needs),
            Some(PauseReason::Manual)
        );
        assert_eq!(Waiting(1).label(), "1 NEEDS YOU");
        assert_eq!(Waiting(3).label(), "3 NEED YOU");
    }
}
