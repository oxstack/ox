//! Animated OX Arcade sprite runner for mobile GPUI views.
//!
//! The scene, its acts and the games behind them are the shared `ox_desk_core::activity`
//! stage, so the phone shows exactly what OX Desktop shows. The runner only paints the
//! stage's rectangles and ticks it on a low-rate timer: 8 fps, 2 fps while waiting.
//!
//! Honors system and in-app Reduce Motion (drawing a still frame instead of ticking) and
//! schedules no timer while the window is inactive, so a backgrounded app burns nothing.
//!
//! Tapping the sprite opens the Pocket Cabinet on the game that matches the act on screen.

use super::{Palette, flame, ox, scene};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Bounds, Context, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Task, Window, canvas,
    div, fill, point, px, rgb, size,
};
use ox_desk_core::pocket_arcade::CartridgeGame;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub(crate) use scene::Scene;
use scene::{Ink, Stage};

static NEXT_RUNNER_ID: AtomicU64 = AtomicU64::new(1);

/// Stable turn seed matching desktop's activity strip.
#[allow(dead_code)]
pub(crate) fn seed(thread: &str, turn: &str) -> u64 {
    scene::seed(thread, turn)
}

/// Paint one frame of the stage on the 20x11 pixel grid: a few quads, no allocation.
fn cabinet(p: Palette, stage: Stage) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            stage.draw(&mut |x: i32, y: i32, w: i32, h: i32, ink: Ink| {
                let color = match ink {
                    Ink::Fg => p.fg,
                    Ink::Accent => p.accent,
                    Ink::OnAccent => p.on_accent,
                    Ink::Warning => p.warning,
                    Ink::Success => p.success,
                    Ink::Error => p.error,
                    Ink::Line => p.line,
                    Ink::Panel => p.panel,
                };
                let at = bounds.origin + point(px(x as f32 * 2.), px(y as f32 * 2.));
                window.paint_quad(fill(
                    Bounds::new(at, size(px(w as f32 * 2.), px(h as f32 * 2.))),
                    rgb(color),
                ));
            });
        },
    )
    .w(px(scene::GRID.0 as f32 * 2.))
    .h(px(scene::GRID.1 as f32 * 2.))
    .flex_shrink_0()
}

fn sprite_for(p: Palette, stage: Stage) -> AnyElement {
    match stage.scene() {
        Scene::Fire => flame(p, stage.frame()).into_any_element(),
        Scene::Loading => ox(p, stage.frame(), 2.).into_any_element(),
        _ => cabinet(p, stage).into_any_element(),
    }
}

/// Emitted once a one-shot finale (`Done`, `GameOver`, `Stopped`) finishes.
#[allow(dead_code)]
pub(crate) struct Finished;

/// Emitted when the user taps an arcade sprite to open the Pocket Cabinet.
pub(crate) struct PlayRequested {
    pub(crate) game: CartridgeGame,
}

/// Animated sprite entity. The stage keeps playing across scene changes (a sweep moves from
/// one act to the next, and a game left for a moment resumes); tapping launches the Pocket
/// Cabinet with the matching retro cartridge.
pub(crate) struct Runner {
    id: u64,
    pub(crate) scene: Scene,
    pub(crate) seed: u64,
    stage: Stage,
    left: Option<u8>,
    tick: Option<Task<()>>,
    lobby: bool,
}

impl EventEmitter<Finished> for Runner {}
impl EventEmitter<PlayRequested> for Runner {}

impl Runner {
    pub(crate) fn new(scene: Scene, seed: u64) -> Self {
        Self {
            id: NEXT_RUNNER_ID.fetch_add(1, Ordering::Relaxed),
            scene,
            seed,
            stage: Stage::new(scene, seed),
            left: scene.one_shot(),
            tick: None,
            lobby: false,
        }
    }

    /// A still ox in an empty conversation; tapping opens Ox Jump.
    pub(crate) fn lobby() -> Self {
        Self {
            lobby: true,
            ..Self::new(Scene::Loading, 0)
        }
    }

    /// Move to another scene without recreating the entity: the stage sweeps to it and a
    /// game seen recently resumes. A finale gets a fresh one-shot count.
    pub(crate) fn set_scene(&mut self, scene: Scene, seed: u64, cx: &mut Context<Self>) {
        if self.scene == scene && self.seed == seed {
            return;
        }
        self.stage.set_scene(scene, seed);
        if self.scene != scene || scene.one_shot().is_some() {
            self.left = scene.one_shot();
            self.tick = None;
        }
        self.scene = scene;
        self.seed = seed;
        cx.notify();
    }

    pub(crate) fn motion_changed(&mut self, cx: &mut Context<Self>) {
        self.tick = None;
        cx.notify();
    }

    /// The game a tap opens: the one on screen, so `motion` is the value the frame was drawn
    /// with.
    fn tapped_game(&self, motion: bool) -> CartridgeGame {
        if self.lobby {
            return CartridgeGame::OxJump;
        }
        self.stage.shown(self.seed, motion).cartridge()
    }
}

impl Render for Runner {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::get(cx);
        if self.left == Some(0) {
            return div().into_any_element();
        }
        let motion = p.motion;
        #[cfg(target_os = "ios")]
        let motion = motion && !super::reduce_motion_enabled();
        let active = window.is_window_active();
        // Animate one tick at a time; with motion off a finale still leaves its slot once.
        let frames = match self.left {
            _ if motion && active && !self.lobby => Some(1),
            Some(left) if active => Some(u64::from(left)),
            _ => None,
        };
        if let Some(frames) = frames.filter(|_| self.tick.is_none()) {
            let wait = Duration::from_millis(self.scene.tick_ms() * frames);
            self.tick = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |runner, cx| {
                    runner.tick = None;
                    if frames == 1 {
                        runner.stage.step();
                    }
                    if let Some(left) = &mut runner.left {
                        *left = left.saturating_sub(frames as u8);
                        if *left == 0 {
                            cx.emit(Finished);
                        }
                    }
                    cx.notify();
                });
            }));
        }
        let sprite = if self.lobby {
            ox(p, 0, 3.).into_any_element()
        } else {
            sprite_for(p, self.stage.shown(self.seed, motion))
        };
        if self.scene == Scene::Fire {
            return sprite;
        }
        div()
            .id(("ox-arcade-sprite", self.id))
            .when(self.lobby, |ox| {
                ox.w(px(72.))
                    .h(px(48.))
                    .flex()
                    .items_center()
                    .justify_center()
            })
            .child(sprite)
            .on_click(cx.listener(move |runner, _, _, cx| {
                super::haptics::trigger(super::haptics::Haptic::Light);
                let game = runner.tapped_game(motion);
                cx.emit(PlayRequested { game });
            }))
            .into_any_element()
    }
}
