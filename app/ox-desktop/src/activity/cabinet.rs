//! Pocket Cabinet popover for OX Desktop.
//!
//! Shares the exact zero-alloc `ox_desk_core::pocket_arcade` engine with OX
//! Mobile: `< 256` bytes while open, `0` entities / `0` timers when closed,
//! keyboard + mouse controls, `Esc` or click-outside dismiss, and auto-pause
//! with score preserved when an approval arrives or a turn finishes. A run left
//! unfinished is kept, whichever way the cabinet was closed.

use crate::appearance::{Palette, Step};
use crate::kit::{
    OVERLAY_RADIUS, SPACE_S, SPACE_XS, button, choice_button, col, micro_label, row, small,
};
use gpui::{prelude::*, *};
use ox_desk_core::pocket_arcade::{
    BOARD_H, BOARD_W, BestScores, CartridgeGame, GameInput, Ink, PauseReason, PocketGame,
    TurnStatus,
};
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

const CELL_PX: f32 = 8.;
const BEST_SCORES_FILE: &str = "arcade-best.json";

/// The player left the cabinet, and with it this game.
pub struct Left {
    pub game: PocketGame,
    /// The agent had paused the game, so offer to go back to it.
    pub interrupted: bool,
}

/// Sidebar `OX` marquee secret easter egg:
/// - Click triggers a 900 ms pixel shimmer.
/// - 5 clicks within 3 seconds launches the Pocket Cabinet even when idle.
#[derive(Default)]
pub struct MarqueeEasterEgg {
    taps: u8,
    window_start: Option<Instant>,
    shimmer_until: Option<Instant>,
}

impl MarqueeEasterEgg {
    const UNLOCK_TAPS: u8 = 5;
    const TAP_WINDOW: Duration = Duration::from_secs(3);
    const SHIMMER_DURATION: Duration = Duration::from_millis(900);

    pub fn tap(&mut self, now: Instant) -> bool {
        self.shimmer_until = Some(now + Self::SHIMMER_DURATION);
        let expired = self
            .window_start
            .is_none_or(|start| now.saturating_duration_since(start) > Self::TAP_WINDOW);
        if expired {
            self.window_start = Some(now);
            self.taps = 1;
            return false;
        }
        self.taps = self.taps.saturating_add(1);
        if self.taps >= Self::UNLOCK_TAPS {
            self.taps = 0;
            self.window_start = None;
            return true;
        }
        false
    }

    pub fn is_shimmering(&self, now: Instant) -> bool {
        self.shimmer_until.is_some_and(|until| now < until)
    }

    pub fn clear_shimmer_if_done(&mut self, now: Instant) -> bool {
        if self.shimmer_until.is_some_and(|until| now >= until) {
            self.shimmer_until = None;
            return true;
        }
        false
    }
}

fn load_best_scores() -> BestScores {
    crate::workspace_state::read_preference::<String>(BEST_SCORES_FILE)
        .map(|raw| BestScores::parse(&raw))
        .unwrap_or_default()
}

/// Save over whatever is on disk now: another host's tab or another window may have set a
/// record since this cabinet opened. Returns what was saved.
fn save_best_scores(directory: &std::path::Path, best: BestScores) -> std::io::Result<BestScores> {
    let path = directory.join(BEST_SCORES_FILE);
    let saved = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<String>(&bytes).ok())
        .map(|raw| BestScores::parse(&raw))
        .unwrap_or_default();
    let merged = best.merge(saved);
    ox_desk_core::state_file::write_json(&path, &merged.encode())?;
    Ok(merged)
}

pub struct PocketCabinet {
    focus: FocusHandle,
    game: PocketGame,
    best: BestScores,
    persisted_best: BestScores,
    status: TurnStatus,
    tick: Option<Task<()>>,
    board_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl EventEmitter<Left> for PocketCabinet {}

impl Focusable for PocketCabinet {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl PocketCabinet {
    pub fn new(game: PocketGame, status: TurnStatus, cx: &mut Context<Self>) -> Self {
        let best = load_best_scores();
        Self {
            focus: cx.focus_handle(),
            game,
            best,
            persisted_best: best,
            status,
            tick: None,
            board_bounds: Rc::new(Cell::new(None)),
        }
    }

    pub fn sync_turn_status(&mut self, status: TurnStatus, cx: &mut Context<Self>) {
        let pause = status.pause_on_change(self.status, self.game.pause_reason());
        let changed = self.status != status;
        self.status = status;
        if let Some(reason) = pause {
            self.game.pause(reason);
            self.tick = None;
            self.flush_best();
            cx.notify();
        } else if changed {
            cx.notify();
        }
    }

    fn flush_best(&mut self) {
        if self.best != self.persisted_best
            && let Some(directory) = ox_desk_core::desktop_behavior::directory()
            && let Ok(saved) = save_best_scores(&directory, self.best)
        {
            self.best = saved;
            self.persisted_best = saved;
        }
    }

    /// The run as it stands, for the owner to keep when it takes the cabinet down.
    pub fn left(&self) -> Left {
        Left {
            game: self.game,
            interrupted: self
                .game
                .pause_reason()
                .is_some_and(PauseReason::is_interruption),
        }
    }

    fn leave(&mut self, cx: &mut Context<Self>) {
        self.flush_best();
        cx.emit(self.left());
    }

    fn play_again(&mut self, cx: &mut Context<Self>) {
        self.game.restart();
        self.tick = None;
        cx.notify();
    }

    fn resume(&mut self, cx: &mut Context<Self>) {
        self.game.resume();
        cx.notify();
    }

    fn apply_pointer(&mut self, pos: Point<Pixels>, tap: bool, cx: &mut Context<Self>) {
        let Some(bounds) = self.board_bounds.get() else {
            return;
        };
        let w = f32::from(bounds.size.width).max(1.);
        let h = f32::from(bounds.size.height).max(1.);
        let xr = ((f32::from(pos.x) - f32::from(bounds.origin.x)) / w).clamp(0., 1.);
        let yr = ((f32::from(pos.y) - f32::from(bounds.origin.y)) / h).clamp(0., 1.);
        self.game.pointer(xr, yr, tap);
        cx.notify();
    }

    fn handle_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        match key {
            "escape" => {
                self.leave(cx);
            }
            "left" | "a" => {
                self.game.input(GameInput::Left);
                cx.notify();
            }
            "right" | "d" => {
                self.game.input(GameInput::Right);
                cx.notify();
            }
            "up" | "w" => {
                self.game.input(GameInput::Up);
                cx.notify();
            }
            "down" | "s" => {
                self.game.input(GameInput::Down);
                cx.notify();
            }
            "space" => {
                let acts = self.game.kind().uses_single_tap()
                    || self.game.kind() == CartridgeGame::Invaders;
                if acts && (self.game.is_running() || self.game.is_ready()) {
                    self.game.input(GameInput::Action);
                } else {
                    self.game.toggle_pause();
                }
                if !self.game.is_running() {
                    self.tick = None;
                }
                cx.notify();
            }
            "p" => {
                self.game.toggle_pause();
                if !self.game.is_running() {
                    self.tick = None;
                }
                cx.notify();
            }
            "r" => self.play_again(cx),
            "1" | "2" | "3" | "4" | "5" => {
                let idx = (key.as_bytes()[0] - b'1') as usize;
                if let Some(&kind) = CartridgeGame::ALL.get(idx) {
                    self.flush_best();
                    self.game.switch(kind);
                    self.tick = None;
                    cx.notify();
                }
            }
            _ => {}
        }
    }
}

impl Drop for PocketCabinet {
    fn drop(&mut self) {
        self.flush_best();
    }
}

impl Render for PocketCabinet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::get(cx);
        let active = window.is_visible() && window.is_window_active();
        if !active {
            self.tick = None;
            if self.game.is_running() {
                self.game.pause(PauseReason::Background);
            }
        } else if self.game.is_running() && self.tick.is_none() {
            let wait = Duration::from_millis(self.game.kind().tick_ms());
            self.tick = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |cabinet, cx| {
                    cabinet.tick = None;
                    let fb = cabinet.game.tick(&mut cabinet.best);
                    if fb.new_best || fb.game_over || fb.milestone {
                        cabinet.flush_best();
                    }
                    cx.notify();
                });
            }));
        }

        let kind = self.game.kind();
        let score = self.game.score();
        let best = self.best.get(kind);
        let new_best = self.game.new_best_active();
        let best_frame = if p.motion {
            self.game.new_best_frame()
        } else {
            u8::MAX
        };
        let paused = self.game.pause_reason();
        let game_over = self.game.is_game_over();
        let status_color = match self.status {
            TurnStatus::NeedsApproval | TurnStatus::Waiting(_) => p.warning,
            TurnStatus::Done | TurnStatus::Running(_) => p.success,
            TurnStatus::Failed => p.error,
            TurnStatus::Idle | TurnStatus::Ended => p.accent,
        };

        let game_snapshot = self.game;
        let bounds_cell = self.board_bounds.clone();
        let board = div()
            .id("desktop-pocket-board")
            .w(px(BOARD_W as f32 * CELL_PX))
            .h(px(BOARD_H as f32 * CELL_PX))
            .flex_shrink_0()
            .rounded(px(4.))
            .overflow_hidden()
            .bg(rgb(p.nav))
            .border_1()
            .border_color(rgb(match paused {
                Some(PauseReason::NeedsApproval) => p.warning,
                Some(PauseReason::TurnDone) => p.success,
                Some(PauseReason::TurnFailed) => p.error,
                _ if game_over => p.error,
                _ => p.line_strong,
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|cabinet, event: &MouseDownEvent, _, cx| {
                    cabinet.apply_pointer(event.position, true, cx);
                }),
            )
            .on_mouse_move(cx.listener(|cabinet, event: &MouseMoveEvent, _, cx| {
                if !cabinet.game.kind().uses_single_tap() && !cabinet.game.kind().uses_dpad() {
                    cabinet.apply_pointer(event.position, false, cx);
                }
            }))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        bounds_cell.set(Some(bounds));
                        game_snapshot.draw(&mut |x, y, w, h, ink| {
                            let color = match ink {
                                Ink::Bg => p.nav,
                                Ink::Panel => p.panel,
                                Ink::Line => p.line,
                                Ink::Fg => p.fg,
                                Ink::Accent => p.accent,
                                Ink::OnAccent => p.on_accent,
                                Ink::Warning => p.warning,
                                Ink::Success => p.success,
                                Ink::Error => p.error,
                            };
                            let origin = bounds.origin
                                + point(px(x as f32 * CELL_PX), px(y as f32 * CELL_PX));
                            window.paint_quad(fill(
                                Bounds::new(
                                    origin,
                                    size(px(w as f32 * CELL_PX), px(h as f32 * CELL_PX)),
                                ),
                                rgb(color),
                            ));
                        });
                    },
                )
                .size_full(),
            );

        let cartridges =
            row()
                .gap(px(SPACE_XS))
                .flex_wrap()
                .children(CartridgeGame::ALL.into_iter().map(|entry| {
                    choice_button(
                        p,
                        SharedString::from(format!("desktop-cabinet-{}", entry.short_label())),
                        entry.title(),
                        entry == kind,
                        true,
                        cx.listener(move |cabinet, _, _, cx| {
                            cabinet.flush_best();
                            cabinet.game.switch(entry);
                            cabinet.tick = None;
                            cx.notify();
                        }),
                    )
                }));

        let pause_banner = if game_over {
            Some(
                row()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .gap(px(SPACE_S))
                    .p_2()
                    .rounded(px(4.))
                    .bg(rgb(p.nav))
                    .border_1()
                    .border_color(rgb(p.error))
                    .child(
                        div()
                            .text_size(p.text(Step::Meta))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.error))
                            .child(format!("GAME OVER · SCORE {score}")),
                    )
                    .child(button(
                        p,
                        "desktop-cabinet-replay",
                        "Play again",
                        true,
                        true,
                        cx.listener(|cabinet, _, _, cx| cabinet.play_again(cx)),
                    )),
            )
        } else {
            paused.map(|reason| {
                let tone = match reason {
                    PauseReason::NeedsApproval => p.warning,
                    PauseReason::TurnDone => p.success,
                    PauseReason::TurnFailed => p.error,
                    PauseReason::Ready
                    | PauseReason::TurnEnded
                    | PauseReason::Manual
                    | PauseReason::Background => p.accent,
                };
                let mut actions = row().gap(px(SPACE_XS)).flex_shrink_0().ml_auto();
                match reason {
                    PauseReason::Ready => {
                        actions = actions.child(button(
                            p,
                            "desktop-cabinet-start",
                            "Start",
                            true,
                            true,
                            cx.listener(|cabinet, _, _, cx| cabinet.resume(cx)),
                        ));
                    }
                    PauseReason::NeedsApproval => {
                        actions = actions
                            .child(button(
                                p,
                                "desktop-cabinet-review-ask",
                                if matches!(self.status, TurnStatus::Waiting(_)) {
                                    "Show request"
                                } else {
                                    "Review approval"
                                },
                                true,
                                true,
                                cx.listener(|cabinet, _, _, cx| cabinet.leave(cx)),
                            ))
                            .child(button(
                                p,
                                "desktop-cabinet-resume-ask",
                                "Resume",
                                false,
                                true,
                                cx.listener(|cabinet, _, _, cx| cabinet.resume(cx)),
                            ));
                    }
                    PauseReason::TurnEnded | PauseReason::TurnDone | PauseReason::TurnFailed => {
                        actions = actions
                            .child(button(
                                p,
                                "desktop-cabinet-back-chat",
                                "Back to chat",
                                true,
                                true,
                                cx.listener(|cabinet, _, _, cx| cabinet.leave(cx)),
                            ))
                            .child(button(
                                p,
                                "desktop-cabinet-keep-playing",
                                "Keep playing",
                                false,
                                true,
                                cx.listener(|cabinet, _, _, cx| cabinet.resume(cx)),
                            ));
                    }
                    PauseReason::Manual | PauseReason::Background => {
                        actions = actions
                            .child(button(
                                p,
                                "desktop-cabinet-resume",
                                "Resume",
                                true,
                                true,
                                cx.listener(|cabinet, _, _, cx| cabinet.resume(cx)),
                            ))
                            .child(button(
                                p,
                                "desktop-cabinet-restart",
                                "Restart",
                                false,
                                true,
                                cx.listener(|cabinet, _, _, cx| cabinet.play_again(cx)),
                            ));
                    }
                }
                row()
                    // Two buttons go below a long reason instead of out of the card.
                    .flex_wrap()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .gap(px(SPACE_S))
                    .p_2()
                    .rounded(px(4.))
                    .bg(rgb(p.nav))
                    .border_1()
                    .border_color(rgb(tone))
                    .child(
                        div()
                            .text_size(p.text(Step::Meta))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(tone))
                            .child(if score == 0 && reason == PauseReason::Ready {
                                reason.banner_label().to_owned()
                            } else {
                                format!("{} · SCORE {score}", reason.banner_label())
                            }),
                    )
                    .child(actions)
            })
        };

        div()
            .id("desktop-pocket-cabinet-scrim")
            .absolute()
            .inset_0()
            .overflow_y_scroll()
            .occlude()
            .bg(gpui::black().opacity(0.55))
            .flex()
            .justify_center()
            .items_start()
            .py(px(32.))
            .px_3()
            .track_focus(&self.focus)
            .key_context(crate::views::composer_keys::OWN_ESCAPE)
            .on_key_down(cx.listener(|cabinet, event: &KeyDownEvent, _, cx| {
                cabinet.handle_key(event, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|cabinet, _, _, cx| cabinet.leave(cx)),
            )
            .child(
                col()
                    .w_full()
                    .max_w(px(396.))
                    .p_3()
                    .gap(px(SPACE_S))
                    .bg(rgb(p.panel))
                    .border_1()
                    .border_color(rgb(p.line_strong))
                    .rounded(px(OVERLAY_RADIUS))
                    .shadow_lg()
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        row()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .gap(px(SPACE_S))
                            .child(
                                row()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(div().w(px(6.)).h(px(6.)).bg(rgb(status_color)))
                                    .child(micro_label(p, self.status.label())),
                            )
                            .child(
                                row()
                                    .gap(px(SPACE_XS))
                                    // The banner has the button that starts or resumes.
                                    .when(paused.is_none() && !game_over, |controls| {
                                        controls.child(button(
                                            p,
                                            "desktop-cabinet-pause",
                                            "Pause",
                                            false,
                                            true,
                                            cx.listener(|cabinet, _, _, cx| {
                                                cabinet.game.pause(PauseReason::Manual);
                                                cabinet.tick = None;
                                                cx.notify();
                                            }),
                                        ))
                                    })
                                    .child(button(
                                        p,
                                        "desktop-cabinet-close",
                                        "Close",
                                        false,
                                        true,
                                        cx.listener(|cabinet, _, _, cx| cabinet.leave(cx)),
                                    )),
                            ),
                    )
                    .child(cartridges)
                    .child(
                        row()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .min_h(px(super::GRID.1 as f32 * 2.))
                            .child(
                                div()
                                    .text_size(p.text(Step::Meta))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.fg))
                                    .child(format!(
                                        "{} · SCORE {:04} · BEST {:04}",
                                        kind.title().to_ascii_uppercase(),
                                        score,
                                        best
                                    )),
                            )
                            .when(new_best, |r| {
                                r.child(
                                    row()
                                        .gap(px(SPACE_XS))
                                        .items_center()
                                        .child(super::one_up(p, best_frame))
                                        .child(
                                            div()
                                                .text_size(p.text(Step::Label))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(p.warning))
                                                .child("NEW BEST!"),
                                        ),
                                )
                            }),
                    )
                    .child(div().flex().w_full().justify_center().child(board))
                    .children(pause_banner)
                    .child(small(p, kind.desktop_hint())),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{BEST_SCORES_FILE, save_best_scores};
    use ox_desk_core::pocket_arcade::BestScores;

    #[test]
    fn a_record_set_in_another_window_survives_this_one() {
        let dir = tempfile::tempdir().unwrap();
        let ours = BestScores::parse("50,0,0,3,0");
        // The other window saved after this one had read the file.
        save_best_scores(dir.path(), BestScores::parse("10,0,0,40,2")).unwrap();
        let merged = save_best_scores(dir.path(), ours).unwrap();
        assert_eq!(merged, BestScores::parse("50,0,0,40,2"));
        assert_eq!(
            save_best_scores(dir.path(), BestScores::default()).unwrap(),
            merged
        );
        // A failed write is reported, so the cabinet tries again instead of forgetting.
        let not_a_folder = dir.path().join(BEST_SCORES_FILE);
        assert!(save_best_scores(&not_a_folder, ours).is_err());
    }
}
