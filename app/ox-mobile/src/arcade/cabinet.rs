//! Pocket Cabinet: lazy, zero-asset playable micro-arcade overlay for OX Mobile.
//!
//! When closed, `Mobile::cabinet` is `None` (0 timers, 0 entities).
//! When open, a single `< 256`-byte `PocketGame` renders through `paint_quad`
//! on a crisp `40×24` grid, auto-pauses with score preserved on approvals or
//! turn completion, and drops completely on close.

use ox_desk_core::{
    host_protocol::SessionOutcome,
    pocket_arcade::{BOARD_W, PauseReason, PocketGame},
};
use std::time::{Duration, Instant};

/// Live agent status mirrored into the Pocket Cabinet's header strip.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum TurnStatus {
    #[default]
    Idle,
    Running(&'static str),
    NeedsApproval,
    Done,
    Failed,
}

impl TurnStatus {
    /// Pause reason triggered when entering `self` from `previous`.
    pub(crate) fn auto_pause_on_transition(&self, previous: &Self) -> Option<PauseReason> {
        if self == previous {
            return None;
        }
        match self {
            Self::NeedsApproval => Some(PauseReason::NeedsApproval),
            Self::Done if matches!(previous, Self::Running(_)) => Some(PauseReason::TurnDone),
            Self::Failed if matches!(previous, Self::Running(_)) => Some(PauseReason::TurnFailed),
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Idle => "POCKET ARCADE",
            Self::Running(label) => label,
            Self::NeedsApproval => "NEEDS YOU · INSERT COIN",
            Self::Done => "DONE · HIGH SCORE",
            Self::Failed => "GAME OVER · TURN FAILED",
        }
    }

    /// Derive the cabinet's live lifecycle state from real conversation state,
    /// independently of whether decorative finale animations are enabled under
    /// Reduce Motion.
    #[allow(dead_code)]
    pub(crate) fn for_conversation(
        has_ask: bool,
        active_label: Option<&'static str>,
        last_outcome: Option<SessionOutcome>,
        transcript_ended: bool,
    ) -> Self {
        if has_ask {
            return Self::NeedsApproval;
        }
        if let Some(label) = active_label {
            return Self::Running(label);
        }
        match last_outcome {
            Some(SessionOutcome::Completed) => Self::Done,
            Some(SessionOutcome::Failed | SessionOutcome::Stopped) => Self::Failed,
            None if transcript_ended => Self::Failed,
            None => Self::Idle,
        }
    }
}

/// Events emitted by `PocketCabinet` to its parent screen.
#[allow(dead_code)]
pub(crate) enum CabinetEvent {
    Close,
    /// Stash the paused game (`<= 256` bytes, 0 timers) so the player can answer
    /// an approval and resume with their exact board and score intact.
    StashForApproval(PocketGame),
}

/// Choose an integer pixel cell size (`4..=8`) so the `40×24` board stays crisp
/// and never overflows narrow screens.
#[allow(dead_code)]
pub(crate) fn cell_px(viewport_width: f32) -> f32 {
    let available = (viewport_width - 56.).max(160.);
    (available / BOARD_W as f32).floor().clamp(4., 8.)
}

/// Secret Home-header marquee easter egg:
/// - Any tap triggers a crisp 1-second pixel shimmer.
/// - 3 taps reveal the hidden Home scene.
/// - 5 taps within 3 seconds unlocks the Pocket Cabinet directly even when idle.
#[derive(Default)]
#[allow(dead_code)]
pub(crate) struct MarqueeEasterEgg {
    taps: u8,
    window_start: Option<Instant>,
    shimmer_until: Option<Instant>,
}

impl MarqueeEasterEgg {
    const UNLOCK_TAPS: u8 = 5;
    const TAP_WINDOW: Duration = Duration::from_secs(3);
    const SHIMMER_DURATION: Duration = Duration::from_millis(900);

    /// Record a marquee tap at `now`. Returns `true` when the secret unlock triggers.
    #[allow(dead_code)]
    pub(crate) fn tap(&mut self, now: Instant) -> bool {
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

    #[allow(dead_code)]
    pub(crate) fn reveals_scene(&self) -> bool {
        self.taps == 3
    }

    #[allow(dead_code)]
    pub(crate) fn is_shimmering(&self, now: Instant) -> bool {
        self.shimmer_until.is_some_and(|until| now < until)
    }

    #[allow(dead_code)]
    pub(crate) fn clear_shimmer_if_done(&mut self, now: Instant) -> bool {
        if self.shimmer_until.is_some_and(|until| now >= until) {
            self.shimmer_until = None;
            return true;
        }
        false
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
mod gpui_cabinet {
    use super::{CabinetEvent, TurnStatus, cell_px};
    use crate::{
        arcade::{self, Palette, Tone, haptics},
        mobile::{button, column},
        preferences,
    };
    use gpui::{
        Bounds, Context, EventEmitter, FontWeight, InteractiveElement as _, IntoElement,
        MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement as _, Pixels, Render,
        Styled as _, Task, Window, canvas, div, fill, point, prelude::FluentBuilder as _, px, rgb,
        size,
    };
    use gpui_component::{ActiveTheme as _, Selectable as _, button::ButtonVariants as _};
    use ox_desk_core::pocket_arcade::{
        BOARD_H, BOARD_W, BestScores, CartridgeGame, GameInput, Ink, PauseReason, PocketGame,
        TickFeedback,
    };
    use std::{cell::Cell, rc::Rc, time::Duration};

    pub(crate) struct PocketCabinet {
        game: PocketGame,
        best: BestScores,
        persisted_best: BestScores,
        status: TurnStatus,
        tick: Option<Task<()>>,
        board_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    }

    impl EventEmitter<CabinetEvent> for PocketCabinet {}

    impl PocketCabinet {
        pub(crate) fn new(game: PocketGame, status: TurnStatus) -> Self {
            let best = preferences::load_arcade_best_scores();
            Self {
                game,
                best,
                persisted_best: best,
                status,
                tick: None,
                board_bounds: Rc::new(Cell::new(None)),
            }
        }

        pub(crate) fn sync_turn_status(&mut self, status: TurnStatus, cx: &mut Context<Self>) {
            let pause = status.auto_pause_on_transition(&self.status);
            let changed = self.status != status;
            self.status = status;
            if let Some(reason) = pause {
                self.game.pause(reason);
                self.tick = None;
                self.flush_best();
                match reason {
                    PauseReason::NeedsApproval => haptics::trigger(haptics::Haptic::Warning),
                    PauseReason::TurnDone => haptics::trigger(haptics::Haptic::Success),
                    PauseReason::TurnFailed => haptics::trigger(haptics::Haptic::Error),
                    _ => {}
                }
                cx.notify();
            } else if changed {
                cx.notify();
            }
        }

        /// The board to resume later, or nothing once the round is over.
        pub(crate) fn paused_game(&self) -> Option<PocketGame> {
            let mut game = self.game;
            if game.is_running() {
                game.pause(PauseReason::Manual);
            }
            (!game.is_game_over()).then_some(game)
        }

        fn flush_best(&mut self) {
            if self.best != self.persisted_best {
                self.persisted_best = self.best;
                let _ = preferences::save_arcade_best_scores(self.best);
            }
        }

        fn handle_feedback(&mut self, fb: TickFeedback) {
            if fb.game_over || fb.hurt {
                haptics::trigger(haptics::Haptic::Error);
            } else if fb.milestone || fb.new_best {
                haptics::trigger(haptics::Haptic::Success);
            } else if fb.scored {
                haptics::trigger(haptics::Haptic::Medium);
            } else if fb.bounce {
                haptics::trigger(haptics::Haptic::Light);
            }
            if fb.new_best || fb.game_over || fb.milestone {
                self.flush_best();
            }
        }

        fn apply_pointer(&mut self, pos: gpui::Point<Pixels>, tap: bool, cx: &mut Context<Self>) {
            let Some(bounds) = self.board_bounds.get() else {
                return;
            };
            let w = f32::from(bounds.size.width).max(1.);
            let h = f32::from(bounds.size.height).max(1.);
            let xr = ((f32::from(pos.x) - f32::from(bounds.origin.x)) / w).clamp(0., 1.);
            let yr = ((f32::from(pos.y) - f32::from(bounds.origin.y)) / h).clamp(0., 1.);
            self.game.pointer(xr, yr, tap);
            if tap && self.game.kind().uses_single_tap() && self.game.is_running() {
                haptics::trigger(haptics::Haptic::Light);
            }
            cx.notify();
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
            let active = window.is_window_active();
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
                        cabinet.handle_feedback(fb);
                        cx.notify();
                    });
                }));
            }

            let kind = self.game.kind();
            let score = self.game.score();
            let best = self.best.get(kind);
            let new_best = self.game.new_best_active();
            let paused = self.game.pause_reason();
            let game_over = self.game.is_game_over();
            let cell = cell_px(f32::from(window.viewport_size().width));
            let board_w = BOARD_W as f32 * cell;
            let board_h = BOARD_H as f32 * cell;

            let status_tone = match &self.status {
                TurnStatus::NeedsApproval => Tone::Warning,
                TurnStatus::Done => Tone::Success,
                TurnStatus::Failed => Tone::Error,
                TurnStatus::Running(_) => Tone::Success,
                TurnStatus::Idle => Tone::Accent,
            };

            let game_snapshot = self.game;
            let bounds_cell = self.board_bounds.clone();
            let board_canvas = div()
                .id("pocket-cabinet-board")
                .w(px(board_w))
                .h(px(board_h))
                .flex_shrink_0()
                .rounded(px(4.))
                .overflow_hidden()
                .bg(rgb(p.nav))
                .border_1()
                .border_color(rgb(match paused {
                    Some(PauseReason::NeedsApproval) => p.warning,
                    Some(PauseReason::TurnDone) => p.success,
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
                    if event.pressed_button == Some(MouseButton::Left) {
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
                                let origin =
                                    bounds.origin + point(px(x as f32 * cell), px(y as f32 * cell));
                                window.paint_quad(fill(
                                    Bounds::new(
                                        origin,
                                        size(px(w as f32 * cell), px(h as f32 * cell)),
                                    ),
                                    rgb(color),
                                ));
                            });
                        },
                    )
                    .size_full(),
                );

            let cartridge_row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .children(CartridgeGame::ALL.into_iter().map(|entry| {
                    button(
                        gpui::SharedString::from(format!("cabinet-game-{}", entry.short_label())),
                        entry.short_label(),
                    )
                    .selected(entry == kind)
                    .on_click(cx.listener(move |cabinet, _, _, cx| {
                        haptics::trigger(haptics::Haptic::Light);
                        cabinet.flush_best();
                        cabinet.game.switch(entry);
                        cabinet.tick = None;
                        cx.notify();
                    }))
                }));

            let pause_or_over_banner = if game_over {
                Some(
                    column()
                        .gap(px(8.))
                        .p(px(10.))
                        .rounded(px(arcade::CONTROL_RADIUS))
                        .bg(rgb(p.nav))
                        .border_1()
                        .border_color(rgb(p.error))
                        .child(arcade::status_pill(
                            p,
                            Tone::Error,
                            format!("GAME OVER · SCORE {score}"),
                            cx,
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(8.))
                                .child(
                                    arcade::primary_keycap(
                                        button("cabinet-replay", "Play again"),
                                        p,
                                    )
                                    .flex_1()
                                    .on_click(cx.listener(
                                        |cabinet, _, _, cx| {
                                            haptics::trigger(haptics::Haptic::Light);
                                            cabinet.game.restart();
                                            cabinet.tick = None;
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    button("cabinet-over-close", "Back to chat")
                                        .flex_1()
                                        .on_click(cx.listener(|cabinet, _, _, cx| {
                                            haptics::trigger(haptics::Haptic::Light);
                                            cabinet.flush_best();
                                            cx.emit(CabinetEvent::Close);
                                        })),
                                ),
                        ),
                )
            } else {
                paused.map(|reason| {
                    let tone = match reason {
                        PauseReason::NeedsApproval => Tone::Warning,
                        PauseReason::TurnDone => Tone::Success,
                        PauseReason::TurnFailed => Tone::Error,
                        PauseReason::Manual | PauseReason::Background => Tone::Accent,
                    };
                    let mut actions = div().flex().flex_wrap().gap(px(8.));
                    match reason {
                        PauseReason::NeedsApproval => {
                            actions = actions
                                .child(
                                    arcade::primary_keycap(
                                        button("cabinet-review-ask", "Review approval"),
                                        p,
                                    )
                                    .flex_1()
                                    .on_click(cx.listener(
                                        |cabinet, _, _, cx| {
                                            haptics::trigger(haptics::Haptic::Light);
                                            cabinet.flush_best();
                                            cx.emit(CabinetEvent::StashForApproval(cabinet.game));
                                        },
                                    )),
                                )
                                .child(button("cabinet-resume-ask", "Resume").flex_1().on_click(
                                    cx.listener(|cabinet, _, _, cx| {
                                        haptics::trigger(haptics::Haptic::Light);
                                        cabinet.game.resume();
                                        cx.notify();
                                    }),
                                ));
                        }
                        PauseReason::TurnDone | PauseReason::TurnFailed => {
                            actions = actions
                                .child(
                                    arcade::primary_keycap(
                                        button("cabinet-back-chat", "Back to chat"),
                                        p,
                                    )
                                    .flex_1()
                                    .on_click(cx.listener(
                                        |cabinet, _, _, cx| {
                                            haptics::trigger(haptics::Haptic::Light);
                                            cabinet.flush_best();
                                            cx.emit(CabinetEvent::Close);
                                        },
                                    )),
                                )
                                .child(
                                    button("cabinet-keep-playing", "Keep playing")
                                        .flex_1()
                                        .on_click(cx.listener(|cabinet, _, _, cx| {
                                            haptics::trigger(haptics::Haptic::Light);
                                            cabinet.game.resume();
                                            cx.notify();
                                        })),
                                );
                        }
                        PauseReason::Manual | PauseReason::Background => {
                            actions = actions
                                .child(
                                    arcade::primary_keycap(button("cabinet-resume", "Resume"), p)
                                        .flex_1()
                                        .on_click(cx.listener(|cabinet, _, _, cx| {
                                            haptics::trigger(haptics::Haptic::Light);
                                            cabinet.game.resume();
                                            cx.notify();
                                        })),
                                )
                                .child(button("cabinet-restart", "Restart").flex_1().on_click(
                                    cx.listener(|cabinet, _, _, cx| {
                                        haptics::trigger(haptics::Haptic::Light);
                                        cabinet.game.restart();
                                        cabinet.tick = None;
                                        cx.notify();
                                    }),
                                ));
                        }
                    }
                    column()
                        .gap(px(8.))
                        .p(px(10.))
                        .rounded(px(arcade::CONTROL_RADIUS))
                        .bg(rgb(p.nav))
                        .border_1()
                        .border_color(rgb(tone.color(p)))
                        .child(arcade::status_pill(
                            p,
                            tone,
                            format!("{} · SCORE {score}", reason.banner_label()),
                            cx,
                        ))
                        .child(actions)
                })
            };

            let controls =
                if kind.uses_single_tap() {
                    div().flex().gap(px(8.)).child(
                        arcade::primary_keycap(button("cabinet-jump", "▲ Jump"), p)
                            .flex_1()
                            .on_click(cx.listener(|cabinet, _, _, cx| {
                                haptics::trigger(haptics::Haptic::Light);
                                cabinet.game.input(GameInput::Action);
                                cx.notify();
                            })),
                    )
                } else if kind.uses_dpad() {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(button("cabinet-left", "◀").flex_1().on_click(cx.listener(
                            |cabinet, _, _, cx| {
                                haptics::trigger(haptics::Haptic::Light);
                                cabinet.game.input(GameInput::Left);
                                cx.notify();
                            },
                        )))
                        .child(button("cabinet-up", "▲").flex_1().on_click(cx.listener(
                            |cabinet, _, _, cx| {
                                haptics::trigger(haptics::Haptic::Light);
                                cabinet.game.input(GameInput::Up);
                                cx.notify();
                            },
                        )))
                        .child(button("cabinet-down", "▼").flex_1().on_click(cx.listener(
                            |cabinet, _, _, cx| {
                                haptics::trigger(haptics::Haptic::Light);
                                cabinet.game.input(GameInput::Down);
                                cx.notify();
                            },
                        )))
                        .child(button("cabinet-right", "▶").flex_1().on_click(cx.listener(
                            |cabinet, _, _, cx| {
                                haptics::trigger(haptics::Haptic::Light);
                                cabinet.game.input(GameInput::Right);
                                cx.notify();
                            },
                        )))
                } else if kind.uses_vertical_axis() {
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(
                            button("cabinet-pong-up", "▲ Up")
                                .flex_1()
                                .on_click(cx.listener(|cabinet, _, _, cx| {
                                    haptics::trigger(haptics::Haptic::Light);
                                    cabinet.game.input(GameInput::Up);
                                    cx.notify();
                                })),
                        )
                        .child(button("cabinet-pong-down", "Down ▼").flex_1().on_click(
                            cx.listener(|cabinet, _, _, cx| {
                                haptics::trigger(haptics::Haptic::Light);
                                cabinet.game.input(GameInput::Down);
                                cx.notify();
                            }),
                        ))
                } else {
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(button("cabinet-move-left", "◀ Left").flex_1().on_click(
                            cx.listener(|cabinet, _, _, cx| {
                                haptics::trigger(haptics::Haptic::Light);
                                cabinet.game.input(GameInput::Left);
                                cx.notify();
                            }),
                        ))
                        .child(button("cabinet-move-right", "Right ▶").flex_1().on_click(
                            cx.listener(|cabinet, _, _, cx| {
                                haptics::trigger(haptics::Haptic::Light);
                                cabinet.game.input(GameInput::Right);
                                cx.notify();
                            }),
                        ))
                };

            arcade::card(p)
                .border_color(rgb(p.line_strong))
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(arcade::status_pill(p, status_tone, self.status.label(), cx))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    button(
                                        "cabinet-pause-toggle",
                                        if paused.is_some() { "Resume" } else { "Pause" },
                                    )
                                    .ghost()
                                    .on_click(cx.listener(
                                        |cabinet, _, _, cx| {
                                            haptics::trigger(haptics::Haptic::Light);
                                            cabinet.game.toggle_pause();
                                            if !cabinet.game.is_running() {
                                                cabinet.tick = None;
                                            }
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(button("cabinet-close", "Close").on_click(cx.listener(
                                    |cabinet, _, _, cx| {
                                        haptics::trigger(haptics::Haptic::Light);
                                        cabinet.flush_best();
                                        cx.emit(CabinetEvent::Close);
                                    },
                                ))),
                        ),
                )
                .child(cartridge_row)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.fg))
                                .child(format!(
                                    "{} · SCORE {:04} · BEST {:04}",
                                    kind.title().to_ascii_uppercase(),
                                    score,
                                    best
                                )),
                        )
                        .when(new_best, |row| {
                            row.child(arcade::status_pill(p, Tone::Warning, "NEW BEST!", cx))
                        }),
                )
                .child(div().flex().w_full().justify_center().child(board_canvas))
                .when_some(pause_or_over_banner, |card, banner| card.child(banner))
                .when(paused.is_none() && !game_over, |card| {
                    card.child(controls).child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child(kind.touch_hint()),
                    )
                })
        }
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) use gpui_cabinet::PocketCabinet;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_status_auto_pauses_only_on_meaningful_transitions() {
        assert_eq!(
            TurnStatus::NeedsApproval.auto_pause_on_transition(&TurnStatus::Running("Thinking")),
            Some(PauseReason::NeedsApproval)
        );
        // Repeating the same state does not re-pause after the user tapped Resume.
        assert_eq!(
            TurnStatus::NeedsApproval.auto_pause_on_transition(&TurnStatus::NeedsApproval),
            None
        );
        assert_eq!(
            TurnStatus::Done.auto_pause_on_transition(&TurnStatus::Running("Building")),
            Some(PauseReason::TurnDone)
        );
        // Opening the cabinet while already idle/done does not immediately pause.
        assert_eq!(
            TurnStatus::Done.auto_pause_on_transition(&TurnStatus::Idle),
            None
        );
        assert_eq!(
            TurnStatus::Failed.auto_pause_on_transition(&TurnStatus::Running("Testing")),
            Some(PauseReason::TurnFailed)
        );
    }

    #[test]
    fn conversation_status_detects_done_and_failed_without_finale_animation() {
        let running = TurnStatus::for_conversation(false, Some("Thinking"), None, false);
        assert_eq!(running, TurnStatus::Running("Thinking"));

        let done =
            TurnStatus::for_conversation(false, None, Some(SessionOutcome::Completed), false);
        assert_eq!(done, TurnStatus::Done);
        assert_eq!(
            done.auto_pause_on_transition(&running),
            Some(PauseReason::TurnDone)
        );

        let failed = TurnStatus::for_conversation(false, None, Some(SessionOutcome::Failed), true);
        assert_eq!(failed, TurnStatus::Failed);
        assert_eq!(
            failed.auto_pause_on_transition(&running),
            Some(PauseReason::TurnFailed)
        );

        let ask = TurnStatus::for_conversation(true, Some("Thinking"), None, false);
        assert_eq!(ask, TurnStatus::NeedsApproval);
        assert_eq!(
            ask.auto_pause_on_transition(&running),
            Some(PauseReason::NeedsApproval)
        );
    }

    #[test]
    fn marquee_easter_egg_shimmers_and_unlocks_on_five_quick_taps() {
        let mut egg = MarqueeEasterEgg::default();
        let t0 = Instant::now();
        for i in 0..4 {
            assert!(!egg.tap(t0 + Duration::from_millis(i * 200)));
            assert_eq!(egg.reveals_scene(), i == 2);
            assert!(egg.is_shimmering(t0 + Duration::from_millis(i * 200 + 100)));
        }
        assert!(egg.tap(t0 + Duration::from_millis(900)));
        assert!(egg.clear_shimmer_if_done(t0 + Duration::from_secs(5)));
        assert!(!egg.is_shimmering(t0 + Duration::from_secs(5)));
    }

    #[test]
    fn cell_size_fits_narrow_and_wide_phones_as_crisp_integers() {
        assert_eq!(cell_px(320.), 6.);
        assert_eq!(cell_px(390.), 8.);
        assert_eq!(cell_px(430.), 8.);
        assert_eq!(cell_px(220.), 4.);
    }
}
