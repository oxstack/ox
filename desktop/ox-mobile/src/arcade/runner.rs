//! Animated 8-fps OX Arcade sprite runner for mobile GPUI views.
//!
//! Honors system Reduce Motion (drawing the crisp key frame instead of ticking)
//! and stops scheduling timers while the window is inactive so backgrounded
//! apps burn zero battery.

use super::{Palette, flame, ox, scene};
use gpui::{
    AnyElement, Bounds, Context, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Task, Window, canvas,
    div, fill, point, px, rgb, size,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub(crate) use scene::Scene;

static NEXT_RUNNER_ID: AtomicU64 = AtomicU64::new(1);

/// Seconds the app has been up: rotates thinking mini-scenes every 12 seconds.
fn uptime() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs()
}

/// Stable turn seed matching desktop's activity strip.
#[allow(dead_code)]
pub(crate) fn seed(thread: &str, turn: &str) -> u64 {
    scene::seed(thread, turn)
}

/// Draw one frame of a scene on the 20x11 pixel grid (or the UFO easter egg).
fn cabinet(p: Palette, scene: Scene, variant: u8, frame: u8, bonus: bool) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let mut rect = |x: i32, y: i32, w: i32, h: i32, color: u32| {
                let at = bounds.origin + point(px(x as f32 * 2.), px(y as f32 * 2.));
                window.paint_quad(fill(
                    Bounds::new(at, size(px(w as f32 * 2.), px(h as f32 * 2.))),
                    rgb(color),
                ));
            };
            if bonus {
                // Tap easter egg: an arcade saucer hovers in and drops a shot.
                let beat = i32::from(frame);
                let lift = i32::from((2..6).contains(&frame));
                rect(8, 1 + lift, 4, 1, p.fg);
                rect(6, 2 + lift, 8, 2, p.accent);
                rect(3, 4 + lift, 14, 2, p.fg);
                rect(5, 6 + lift, 10, 1, p.accent);
                for i in 0..3 {
                    rect(
                        6 + i * 3,
                        5 + lift,
                        1,
                        1,
                        if (beat / 2) % 3 == i {
                            p.warning
                        } else {
                            p.line
                        },
                    );
                }
                rect(7 + beat % 6, 8, 1, 2, p.warning);
                return;
            }
            scene::draw(scene, variant, frame, &mut |x, y, w, h, ink| {
                let color = match ink {
                    scene::Ink::Fg => p.fg,
                    scene::Ink::Accent => p.accent,
                    scene::Ink::OnAccent => p.on_accent,
                    scene::Ink::Warning => p.warning,
                    scene::Ink::Success => p.success,
                    scene::Ink::Error => p.error,
                    scene::Ink::Line => p.line,
                    scene::Ink::Panel => p.panel,
                };
                rect(x, y, w, h, color);
            });
        },
    )
    .w(px(scene::GRID.0 as f32 * 2.))
    .h(px(scene::GRID.1 as f32 * 2.))
    .flex_shrink_0()
}

fn sprite_for(scene: Scene, p: Palette, seed: u64, frame: u8, motion: bool) -> AnyElement {
    match scene {
        Scene::Fire => flame(p, frame).into_any_element(),
        Scene::Loading => ox(p, frame, 2.).into_any_element(),
        _ => {
            // A redraw for unrelated content must not rotate the still scene.
            let seconds = if cfg!(target_os = "android") && !motion {
                0
            } else {
                uptime()
            };
            let variant = scene::thinking_variant(seed, seconds);
            cabinet(p, scene, variant, frame, false).into_any_element()
        }
    }
}

/// Emitted once a one-shot finale (`Done`, `GameOver`, `Stopped`) finishes.
#[allow(dead_code)]
pub(crate) struct Finished;

/// Animated sprite entity. Tapping plays the UFO saucer easter egg when motion
/// is enabled, just like OX Desktop.
pub(crate) struct Runner {
    id: u64,
    pub(crate) scene: Scene,
    pub(crate) seed: u64,
    frame: u8,
    left: Option<u8>,
    tick: Option<Task<()>>,
    bonus_frames: u8,
}

impl EventEmitter<Finished> for Runner {}

impl Runner {
    pub(crate) fn new(scene: Scene, seed: u64) -> Self {
        Self {
            id: NEXT_RUNNER_ID.fetch_add(1, Ordering::Relaxed),
            scene,
            seed,
            frame: 0,
            left: scene.one_shot(),
            tick: None,
            bonus_frames: 0,
        }
    }

    /// Update the active scene without recreating the entity or resetting its
    /// clock unnecessarily.
    pub(crate) fn set_scene(&mut self, scene: Scene, seed: u64, cx: &mut Context<Self>) {
        if self.scene == scene && self.seed == seed {
            return;
        }
        self.scene = scene;
        self.seed = seed;
        self.frame = 0;
        self.left = scene.one_shot();
        self.tick = None;
        cx.notify();
    }

    #[cfg(target_os = "android")]
    pub(crate) fn motion_changed(&mut self, cx: &mut Context<Self>) {
        self.tick = None;
        self.bonus_frames = 0;
        cx.notify();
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
        let frames = match self.left {
            _ if motion => Some(1),
            Some(left) => Some(u64::from(left)),
            None => None,
        };
        if let Some(frames) = frames.filter(|_| self.tick.is_none() && window.is_window_active()) {
            let wait = Duration::from_millis(self.scene.tick_ms() * frames);
            self.tick = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |runner, cx| {
                    runner.frame = (runner.frame + 1) % 8;
                    runner.bonus_frames = runner.bonus_frames.saturating_sub(1);
                    runner.tick = None;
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
        let sprite = if !motion {
            sprite_for(self.scene, p, self.seed, self.scene.key_frame(), false)
        } else if self.bonus_frames > 0 {
            cabinet(p, self.scene, 0, self.frame, true).into_any_element()
        } else {
            sprite_for(self.scene, p, self.seed, self.frame, true)
        };
        if self.scene == Scene::Fire || !motion {
            return sprite;
        }
        div()
            .id(("ox-arcade-sprite", self.id))
            .child(sprite)
            .on_click(cx.listener(|runner, _, _, cx| {
                super::haptics::trigger(super::haptics::Haptic::Light);
                runner.bonus_frames = 16;
                cx.notify();
            }))
            .into_any_element()
    }
}
