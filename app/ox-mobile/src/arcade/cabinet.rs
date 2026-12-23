//! Pocket Cabinet: lazy, zero-asset playable micro-arcade overlay for OX Mobile.
//!
//! When closed, `Mobile::cabinet` is `None` (0 timers, 0 entities).
//! When open, a single `< 256`-byte `PocketGame` renders through `paint_quad`
//! on a crisp `40×24` grid and waits for the first move. It pauses when an approval
//! arrives or the turn ends, and a run left unfinished is kept however it was closed.

use ox_desk_core::pocket_arcade::{BOARD_H, BOARD_W};
use std::time::{Duration, Instant};

/// The card around the board: padding and border on both sides.
const CARD_EDGES: f32 = 24.;
/// The rows above and below the board when they are stacked.
const STACKED_ROWS: f32 = 330.;
/// Room for the controls beside the board on a phone held sideways.
const SIDE_COLUMN: f32 = 220.;
const SIDE_GAP: f32 = 12.;

/// Where the board goes in the space the screen leaves for the cabinet.
#[derive(Clone, Copy, Debug, PartialEq)]
#[allow(dead_code)]
pub(crate) struct BoardLayout {
    /// Points per board cell, always whole so the pixels stay crisp.
    pub(crate) cell: f32,
    /// The controls stand beside the board: there is no height to stack them.
    pub(crate) beside: bool,
}

#[allow(dead_code)]
pub(crate) fn board_layout(width: f32, height: f32) -> BoardLayout {
    let beside = height < 480. && width >= 500.;
    let (across, down) = if beside {
        (
            width - CARD_EDGES - SIDE_GAP - SIDE_COLUMN,
            height - CARD_EDGES,
        )
    } else {
        (width - CARD_EDGES, height - STACKED_ROWS)
    };
    let widest = (across / BOARD_W as f32).floor();
    let cell = if beside || width >= 600. {
        widest.min((down / BOARD_H as f32).floor()).clamp(4., 14.)
    } else {
        // A narrow phone scrolls the card before it shrinks the board.
        widest.clamp(4., 8.)
    };
    BoardLayout { cell, beside }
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
    use super::{BoardLayout, CARD_EDGES, SIDE_COLUMN, SIDE_GAP, board_layout};
    use crate::{
        arcade::{self, Palette, Tone, haptics, runner},
        mobile::{button, column},
        preferences,
    };
    use gpui::{
        AnyElement, Bounds, Context, Div, EventEmitter, FontWeight, HitboxBehavior,
        InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Point, Render, Size,
        Styled as _, Task, TouchDragEvent, TouchPhase, Window, canvas, div, fill, point,
        prelude::FluentBuilder as _, px, rgb, size,
    };
    use gpui_component::{ActiveTheme as _, Selectable as _, button::Button};
    use ox_desk_core::pocket_arcade::{
        BOARD_H, BOARD_W, BestScores, CartridgeGame, GameInput, Ink, PauseReason, PocketGame,
        TickFeedback, TurnStatus,
    };
    use std::time::Duration;

    /// The player left the cabinet, and with it this game.
    pub(crate) struct Left {
        pub(crate) game: PocketGame,
        /// The agent had paused the game, so offer to go back to it.
        pub(crate) interrupted: bool,
    }

    /// A finger on the board.
    #[derive(Clone, Copy)]
    struct Finger {
        /// Every event of one drag carries the same start.
        start: Point<Pixels>,
        /// Where the last swipe turned the snake.
        turned: Option<Point<Pixels>>,
    }

    pub(crate) struct PocketCabinet {
        game: PocketGame,
        best: BestScores,
        persisted_best: BestScores,
        status: TurnStatus,
        /// A conversation is behind the cabinet, so leaving goes back to it.
        in_chat: bool,
        room: Size<Pixels>,
        tick: Option<Task<()>>,
        finger: Option<Finger>,
    }

    impl EventEmitter<Left> for PocketCabinet {}

    impl PocketCabinet {
        pub(crate) fn new(game: PocketGame, status: TurnStatus, in_chat: bool) -> Self {
            let best = preferences::load_arcade_best_scores();
            Self {
                game,
                best,
                persisted_best: best,
                status,
                in_chat,
                room: size(px(358.), px(600.)),
                tick: None,
                finger: None,
            }
        }

        /// The space the screen leaves for the cabinet.
        pub(crate) fn set_room(&mut self, room: Size<Pixels>, cx: &mut Context<Self>) {
            if self.room != room {
                self.room = room;
                cx.notify();
            }
        }

        pub(crate) fn sync_turn_status(&mut self, status: TurnStatus, cx: &mut Context<Self>) {
            let pause = status.pause_on_change(self.status, self.game.pause_reason());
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
                    PauseReason::Ready
                    | PauseReason::Manual
                    | PauseReason::TurnEnded
                    | PauseReason::Background => {}
                }
                cx.notify();
            } else if changed {
                cx.notify();
            }
        }

        /// A failed write is tried again at the next record or on close.
        fn flush_best(&mut self) {
            if self.best != self.persisted_best
                && preferences::save_arcade_best_scores(self.best).is_ok()
            {
                self.persisted_best = self.best;
            }
        }

        /// The run as it stands, for the owner to keep when it takes the cabinet down.
        pub(crate) fn left(&self) -> Left {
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

        fn point_at(&mut self, at: Point<Pixels>, board: Bounds<Pixels>, tap: bool) {
            let across = f32::from(at.x - board.origin.x) / f32::from(board.size.width).max(1.);
            let down = f32::from(at.y - board.origin.y) / f32::from(board.size.height).max(1.);
            self.game
                .pointer(across.clamp(0., 1.), down.clamp(0., 1.), tap);
        }

        /// Follow a finger that landed on the board. A paddle or ship goes where the finger is,
        /// a tap jumps, and a swipe turns the snake. The board keeps the drag only while the
        /// game takes it, so a paused cabinet still scrolls.
        fn touch(
            &mut self,
            event: &TouchDragEvent,
            board: Bounds<Pixels>,
            hovered: bool,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) {
            if event.phase == TouchPhase::Started {
                self.finger = None;
                if window.default_prevented() || !hovered || !self.game.takes_touch() {
                    return;
                }
                window.prevent_default();
                self.finger = Some(Finger {
                    start: event.start_position,
                    turned: None,
                });
            }
            let Some(mut finger) = self
                .finger
                .filter(|finger| finger.start == event.start_position)
            else {
                return;
            };
            cx.stop_propagation();
            let swipes = self.game.kind().uses_dpad();
            match event.phase {
                TouchPhase::Started if swipes => {}
                TouchPhase::Started => {
                    self.point_at(event.position, board, true);
                    if self.game.kind().uses_single_tap() {
                        haptics::trigger(haptics::Haptic::Light);
                    }
                }
                TouchPhase::Moved if swipes => {
                    let moved = event.position - finger.turned.unwrap_or(finger.start);
                    if self.game.swipe(moved.x.into(), moved.y.into()) {
                        haptics::trigger(haptics::Haptic::Light);
                        finger.turned = Some(event.position);
                        self.finger = Some(finger);
                    }
                }
                TouchPhase::Moved => self.point_at(event.position, board, false),
                TouchPhase::Ended => {
                    if swipes && finger.turned.is_none() {
                        self.point_at(event.position, board, true);
                    }
                    self.finger = None;
                }
                TouchPhase::Cancelled => self.finger = None,
            }
            cx.notify();
        }

        fn board(&self, p: Palette, cell: f32, cx: &mut Context<Self>) -> impl IntoElement + use<> {
            let game = self.game;
            let entity = cx.entity();
            div()
                .id("pocket-cabinet-board")
                .w(px(BOARD_W as f32 * cell))
                .h(px(BOARD_H as f32 * cell))
                .flex_shrink_0()
                .rounded(px(4.))
                .overflow_hidden()
                .bg(rgb(p.nav))
                .border_1()
                .border_color(rgb(match game.pause_reason() {
                    Some(PauseReason::NeedsApproval) => p.warning,
                    Some(PauseReason::TurnDone) => p.success,
                    Some(PauseReason::TurnFailed) => p.error,
                    _ if game.is_game_over() => p.error,
                    _ => p.line_strong,
                }))
                .child(
                    canvas(
                        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                        move |bounds, hitbox, window, _| {
                            window.on_mouse_event(
                                move |event: &TouchDragEvent, phase, window, cx| {
                                    if phase.bubble() {
                                        let hovered = hitbox.is_hovered(window);
                                        entity.update(cx, |cabinet, cx| {
                                            cabinet.touch(event, bounds, hovered, window, cx);
                                        });
                                    }
                                },
                            );
                            game.draw(&mut |x, y, w, h, ink| {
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
                )
        }

        /// A button that taps back and then acts on the cabinet.
        fn key(
            &self,
            id: &'static str,
            label: &'static str,
            act: impl Fn(&mut Self, &mut Context<Self>) + 'static,
            cx: &mut Context<Self>,
        ) -> Button {
            button(id, label).on_click(cx.listener(move |cabinet, _, _, cx| {
                haptics::trigger(haptics::Haptic::Light);
                act(cabinet, cx);
            }))
        }

        fn move_key(
            &self,
            id: &'static str,
            label: &'static str,
            input: GameInput,
            cx: &mut Context<Self>,
        ) -> Button {
            self.key(
                id,
                label,
                move |cabinet, cx| {
                    cabinet.game.input(input);
                    cx.notify();
                },
                cx,
            )
            .flex_1()
        }

        fn controls(&self, p: Palette, cx: &mut Context<Self>) -> Div {
            let kind = self.game.kind();
            let row = div().flex().items_center().gap(px(8.));
            if kind.uses_single_tap() {
                let jump = self.move_key("cabinet-jump", "▲ Jump", GameInput::Action, cx);
                // Start is the one key-cap until the run begins.
                row.child(if self.game.is_ready() {
                    jump.h(px(arcade::PRIMARY_HEIGHT))
                } else {
                    arcade::primary_keycap(jump, p)
                })
            } else if kind.uses_dpad() {
                row.child(self.move_key("cabinet-left", "◀", GameInput::Left, cx))
                    .child(self.move_key("cabinet-up", "▲", GameInput::Up, cx))
                    .child(self.move_key("cabinet-down", "▼", GameInput::Down, cx))
                    .child(self.move_key("cabinet-right", "▶", GameInput::Right, cx))
            } else if kind.uses_vertical_axis() {
                row.child(self.move_key("cabinet-pong-up", "▲ Up", GameInput::Up, cx))
                    .child(self.move_key("cabinet-pong-down", "Down ▼", GameInput::Down, cx))
            } else {
                row.child(self.move_key("cabinet-move-left", "◀ Left", GameInput::Left, cx))
                    .child(self.move_key("cabinet-move-right", "Right ▶", GameInput::Right, cx))
            }
        }

        /// What stopped the game and what to do about it. None while it runs.
        fn banner(&self, p: Palette, cx: &mut Context<Self>) -> Option<Div> {
            let score = self.game.score();
            let (tone, title, first, second) = if self.game.is_game_over() {
                (
                    Tone::Error,
                    format!("GAME OVER · SCORE {score}"),
                    self.key("cabinet-replay", "Play again", Self::play_again, cx),
                    self.in_chat
                        .then(|| self.key("cabinet-over-close", "Back to chat", Self::leave, cx)),
                )
            } else {
                let reason = self.game.pause_reason()?;
                let tone = match reason {
                    PauseReason::NeedsApproval => Tone::Warning,
                    PauseReason::TurnDone => Tone::Success,
                    PauseReason::TurnFailed => Tone::Error,
                    PauseReason::Ready
                    | PauseReason::TurnEnded
                    | PauseReason::Manual
                    | PauseReason::Background => Tone::Accent,
                };
                let (first, second) = match reason {
                    PauseReason::Ready => {
                        (self.key("cabinet-start", "Start", Self::resume, cx), None)
                    }
                    PauseReason::NeedsApproval => (
                        self.key(
                            "cabinet-review-ask",
                            if self.in_chat {
                                "Review approval"
                            } else {
                                "Show request"
                            },
                            Self::leave,
                            cx,
                        ),
                        Some(self.key("cabinet-resume-ask", "Resume", Self::resume, cx)),
                    ),
                    PauseReason::TurnEnded | PauseReason::TurnDone | PauseReason::TurnFailed => (
                        self.key("cabinet-back-chat", "Back to chat", Self::leave, cx),
                        Some(self.key("cabinet-keep-playing", "Keep playing", Self::resume, cx)),
                    ),
                    PauseReason::Manual | PauseReason::Background => (
                        self.key("cabinet-resume", "Resume", Self::resume, cx),
                        Some(self.key("cabinet-restart", "Restart", Self::play_again, cx)),
                    ),
                };
                let title = if score == 0 && reason == PauseReason::Ready {
                    reason.banner_label().to_owned()
                } else {
                    format!("{} · SCORE {score}", reason.banner_label())
                };
                (tone, title, first, second)
            };
            Some(
                column()
                    .gap(px(8.))
                    .p(px(10.))
                    .rounded(px(arcade::CONTROL_RADIUS))
                    .bg(rgb(p.nav))
                    .border_1()
                    .border_color(rgb(tone.color(p)))
                    .child(arcade::status_pill(p, tone, title, cx))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(8.))
                            .child(arcade::primary_keycap(first, p).flex_1())
                            .children(second.map(|button| button.flex_1())),
                    ),
            )
        }

        fn header(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement + use<> {
            let tone = match self.status {
                TurnStatus::NeedsApproval | TurnStatus::Waiting(_) => Tone::Warning,
                TurnStatus::Done | TurnStatus::Running(_) => Tone::Success,
                TurnStatus::Failed => Tone::Error,
                TurnStatus::Idle | TurnStatus::Ended => Tone::Accent,
            };
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(arcade::status_pill(p, tone, self.status.label(), cx))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        // The banner has the button that starts or resumes.
                        .when(self.game.is_running(), |row| {
                            row.child(self.key(
                                "cabinet-pause",
                                "Pause",
                                |cabinet, cx| {
                                    cabinet.game.pause(PauseReason::Manual);
                                    cabinet.tick = None;
                                    cx.notify();
                                },
                                cx,
                            ))
                        })
                        .child(self.key("cabinet-close", "Close", Self::leave, cx)),
                )
        }

        fn cartridges(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
            let kind = self.game.kind();
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .children(CartridgeGame::ALL.map(|entry| {
                    self.key(
                        entry.title(),
                        entry.title(),
                        move |cabinet, cx| {
                            cabinet.flush_best();
                            cabinet.game.switch(entry);
                            cabinet.tick = None;
                            cx.notify();
                        },
                        cx,
                    )
                    .selected(entry == kind)
                }))
        }

        fn scores(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement + use<> {
            let kind = self.game.kind();
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.))
                // The badge is as tall as this row, so a new best moves nothing.
                .min_h(px(24.))
                .child(
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.fg))
                        .child(format!(
                            "{} · SCORE {:04} · BEST {:04}",
                            kind.title().to_ascii_uppercase(),
                            self.game.score(),
                            self.best.get(kind)
                        )),
                )
                .when(self.game.new_best_active(), |row| {
                    let frame = if p.motion {
                        self.game.new_best_frame()
                    } else {
                        u8::MAX
                    };
                    row.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .child(runner::one_up(p, frame))
                            .child(arcade::status_pill(p, Tone::Warning, "NEW BEST!", cx)),
                    )
                })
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
            if !window.is_window_active() {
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

            let BoardLayout { cell, beside } =
                board_layout(self.room.width.into(), self.room.height.into());
            let board = self.board(p, cell, cx);
            // The controls keep their place when a waiting game starts. A paused Snake keeps
            // its arrows for the cheat code, because a drag on a paused board scrolls.
            let plays = self.game.is_running() || self.game.is_ready();
            let controls = (plays || self.game.takes_cheat()).then(|| {
                column()
                    .gap(px(8.))
                    .child(self.controls(p, cx))
                    .when(plays, |column| {
                        column.child(
                            div()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .text_color(rgb(p.muted))
                                .child(self.game.kind().touch_hint()),
                        )
                    })
            });
            let banner = self.banner(p, cx);
            let card = arcade::card(p)
                .border_color(rgb(p.line_strong))
                .w_full()
                .mx_auto();
            let body: AnyElement = if beside {
                card.max_w(px(BOARD_W as f32 * cell
                    + CARD_EDGES
                    + SIDE_GAP
                    + SIDE_COLUMN * 1.6))
                    .flex_row()
                    .items_start()
                    .gap(px(SIDE_GAP))
                    .child(board)
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .gap(px(10.))
                            .child(self.header(p, cx))
                            .child(self.scores(p, cx))
                            .children(controls)
                            .children(banner)
                            // Last, because a sideways phone has room for the run and little else.
                            .child(self.cartridges(cx)),
                    )
                    .into_any_element()
            } else {
                card.max_w(px((BOARD_W as f32 * cell + CARD_EDGES).max(480.)))
                    .gap(px(10.))
                    .child(self.header(p, cx))
                    .child(self.cartridges(cx))
                    .child(self.scores(p, cx))
                    .child(div().flex().w_full().justify_center().child(board))
                    .children(controls)
                    .children(banner)
                    .into_any_element()
            };
            body
        }
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) use gpui_cabinet::{Left, PocketCabinet};

#[cfg(test)]
mod tests {
    use super::*;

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
        // The width left on phones of 320, 390, 430 and 220 points.
        for (width, cell) in [(288., 6.), (358., 8.), (398., 8.), (188., 4.)] {
            let layout = board_layout(width, 560.);
            assert_eq!((layout.cell, layout.beside), (cell, false), "{width}");
        }
    }

    #[test]
    fn a_sideways_phone_and_a_tablet_show_the_whole_board() {
        // iPhone 390 by 844 on its side, under the header and in the readable column.
        let column = crate::layout::READABLE_WIDTH - 24.;
        let phone = board_layout(column, 290.);
        assert!(phone.beside);
        assert!(phone.cell >= 9., "{phone:?}");
        assert!(BOARD_H as f32 * phone.cell + CARD_EDGES <= 290.);
        assert!(BOARD_W as f32 * phone.cell + CARD_EDGES + SIDE_GAP + SIDE_COLUMN <= column);
        // iPad 1180 by 820: bigger than on a phone, with every row still on screen.
        let tablet = board_layout(column, 700.);
        assert!(!tablet.beside);
        assert_eq!(tablet.cell, 14.);
        assert!(BOARD_H as f32 * tablet.cell + STACKED_ROWS <= 700.);
    }
}
