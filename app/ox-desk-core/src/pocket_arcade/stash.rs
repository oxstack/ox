//! A run set aside while the cabinet is closed: under 256 bytes, no timer.

use super::{CartridgeGame, PauseReason, PocketGame};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stash {
    pub game: PocketGame,
    /// The agent interrupted this run, so offer to go back to it. A run the player closed is
    /// kept without a word.
    pub remind: bool,
}

impl Stash {
    /// Set `game` aside in `slot`. A finished or untouched run is not worth keeping, even if
    /// the agent interrupted it, and leaving one does not cost the player the run already set
    /// aside. Nor does a run without a score replace one that has points.
    pub fn leave(slot: &mut Option<Self>, game: PocketGame, interrupted: bool) {
        if game.is_game_over() || !game.is_started() {
            return;
        }
        let scored = game.score() > 0;
        if scored || (interrupted && slot.is_none_or(|kept| kept.game.score() == 0)) {
            *slot = Some(Self {
                game,
                remind: interrupted,
            });
        }
    }

    /// The game to show when the player asks for `wanted`: the run set aside when it is that
    /// game, else a new one. Asking for no game in particular takes any run. The run waits
    /// for the first move.
    pub fn open(
        slot: &mut Option<Self>,
        wanted: Option<CartridgeGame>,
        seed: &mut u32,
    ) -> PocketGame {
        if let Some(mut saved) =
            slot.take_if(|saved| wanted.is_none_or(|kind| kind == saved.game.kind()))
        {
            saved.game.pause(PauseReason::Ready);
            return saved.game;
        }
        *seed = seed.wrapping_add(1);
        PocketGame::new(wanted.unwrap_or(CartridgeGame::Breakout), *seed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pocket_arcade::{BestScores, GameInput};

    fn played() -> PocketGame {
        let mut game = PocketGame::new(CartridgeGame::OxJump, 7);
        game.input(GameInput::Action);
        for _ in 0..16 {
            game.tick(&mut BestScores::default());
        }
        assert!(game.score() > 0);
        game
    }

    #[test]
    fn a_closed_run_comes_back_for_its_own_game_and_waits_for_a_move() {
        let mut slot = None;
        let mut seed = 1;
        let run = played();
        Stash::leave(&mut slot, run, false);
        assert!(!slot.unwrap().remind);
        // Another game opens fresh and the run stays set aside.
        let snake = Stash::open(&mut slot, Some(CartridgeGame::Snake), &mut seed);
        assert_eq!((snake.kind(), snake.score()), (CartridgeGame::Snake, 0));
        Stash::leave(&mut slot, snake, false);
        let mut back = Stash::open(&mut slot, Some(CartridgeGame::OxJump), &mut seed);
        assert_eq!(back.score(), run.score());
        assert_eq!(back.pause_reason(), Some(PauseReason::Ready));
        back.input(GameInput::Up);
        assert!(back.is_running());
        assert!(slot.is_none());
    }

    #[test]
    fn an_interrupted_game_without_a_score_never_costs_a_kept_run() {
        let run = played();
        let mut slot = None;
        Stash::leave(&mut slot, run, false);
        // Opened, and an approval arrived before the first move.
        let mut untouched = PocketGame::new(CartridgeGame::Pong, 3);
        untouched.pause(PauseReason::NeedsApproval);
        Stash::leave(&mut slot, untouched, true);
        // Played for a moment without scoring.
        let mut scoreless = PocketGame::new(CartridgeGame::Snake, 3);
        scoreless.input(GameInput::Up);
        scoreless.tick(&mut BestScores::default());
        scoreless.pause(PauseReason::NeedsApproval);
        assert_eq!(scoreless.score(), 0);
        Stash::leave(&mut slot, scoreless, true);
        assert_eq!(slot.unwrap().game, run);
        assert!(!slot.unwrap().remind);

        let mut empty = None;
        Stash::leave(&mut empty, untouched, true);
        assert!(empty.is_none());
        Stash::leave(&mut empty, scoreless, true);
        assert_eq!(empty.unwrap().game.kind(), CartridgeGame::Snake);
    }

    #[test]
    fn asking_for_no_game_in_particular_takes_any_run() {
        let mut slot = None;
        let mut seed = 1;
        Stash::leave(&mut slot, played(), true);
        assert!(slot.unwrap().remind);
        assert_eq!(
            Stash::open(&mut slot, None, &mut seed).kind(),
            CartridgeGame::OxJump
        );
        assert_eq!(
            Stash::open(&mut slot, None, &mut seed).kind(),
            CartridgeGame::Breakout
        );
    }
}
