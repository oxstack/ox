//! Scoped clipboard copy controls and transient visual feedback for mobile code
//! blocks and expanded commands.

use crate::arcade::{self, Palette, mix};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

/// How long copy confirmation or failure feedback stays visible before reverting.
pub(crate) const FEEDBACK_FOR: Duration = Duration::from_millis(1_500);

/// Visual height of the subtle copy pill centered inside the 44pt touch target.
pub(crate) const PILL_HEIGHT: f32 = 30.;

/// Top and right inset inside `gpui-base`'s 8pt-inset `code_block_actions` slot,
/// placing the visual pill 12pt from both edges of the code block.
pub(crate) const ACTIONS_INSET: f32 = 4.;

/// Top padding on mobile fenced code blocks: clears the full 44pt touch target
/// (`8pt + 44pt = 52pt`) with a 2pt buffer and matches the 12pt top/right margin
/// below the 30pt visual pill (`12pt + 30pt + 12pt = 54pt`).
pub(crate) const CODE_BLOCK_TOP_PAD: f32 = 54.;

const MAX_FEEDBACK_ENTRIES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CopyState {
    Idle,
    Copied,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PillColors {
    pub(crate) bg: u32,
    pub(crate) border: u32,
    pub(crate) fg: u32,
    pub(crate) active_bg: u32,
    pub(crate) active_border: u32,
    pub(crate) active_fg: u32,
}

/// Colors for the subtle OX Arcade copy pill on either a code card (`p.panel`)
/// or a recessed command well (`p.nav`).
pub(crate) const fn pill_colors(p: Palette, surface: u32, state: CopyState) -> PillColors {
    match state {
        CopyState::Idle => {
            let bg = if surface == p.panel {
                mix(p.panel, p.bg, 45)
            } else {
                p.panel
            };
            PillColors {
                bg,
                border: p.line,
                fg: p.muted,
                active_bg: arcade::pressed_card_bg(p),
                active_border: p.accent,
                active_fg: p.fg,
            }
        }
        CopyState::Copied => {
            let bg = mix(surface, p.success, 10);
            PillColors {
                bg,
                border: p.success,
                fg: p.success,
                active_bg: bg,
                active_border: p.success,
                active_fg: p.success,
            }
        }
        CopyState::Failed => {
            let bg = mix(surface, p.error, 10);
            PillColors {
                bg,
                border: p.error,
                fg: p.error,
                active_bg: bg,
                active_border: p.error,
                active_fg: p.error,
            }
        }
    }
}

/// Build a collision-resistant feedback key scoped to one host, thread, turn,
/// item, optional markdown span, and text payload so copying one block never
/// lights up a duplicate block elsewhere.
pub(crate) fn scoped_key(
    origin: &str,
    owner: &str,
    turn: &str,
    item: &str,
    span: Option<(usize, usize)>,
    text: &str,
) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut feed = |bytes: &[u8]| {
        for &byte in bytes {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for part in [origin, owner, turn, item] {
        feed(&(part.len() as u64).to_le_bytes());
        feed(part.as_bytes());
    }
    match span {
        Some((start, end)) => {
            feed(&[1]);
            feed(&(start as u64).to_le_bytes());
            feed(&(end as u64).to_le_bytes());
        }
        None => feed(&[0]),
    }
    feed(&(text.len() as u64).to_le_bytes());
    feed(text.as_bytes());
    format!("code-copy:{hash:016x}")
}

/// Quoting and copying a message share the expiry behavior, never the confirmation.
pub(crate) fn quote_key(
    origin: &str,
    owner: &str,
    key: &ox_desk_core::transcript::ItemKey,
) -> String {
    format!(
        "quote:{}",
        scoped_key(origin, owner, &key.turn, &key.item, None, "")
    )
}

#[derive(Default)]
struct FeedbackStore {
    entries: HashMap<String, (CopyState, Instant)>,
}

impl FeedbackStore {
    fn state_at(&self, key: &str, now: Instant) -> CopyState {
        self.entries
            .get(key)
            .filter(|(_, at)| now.saturating_duration_since(*at) < FEEDBACK_FOR)
            .map_or(CopyState::Idle, |(state, _)| *state)
    }

    fn record_at(&mut self, key: String, state: CopyState, now: Instant) {
        self.entries
            .retain(|_, (_, at)| now.saturating_duration_since(*at) < FEEDBACK_FOR);
        if self.entries.len() >= MAX_FEEDBACK_ENTRIES
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(key, (state, now));
    }

    fn expire_at(&mut self, key: &str, recorded_at: Instant) {
        if self
            .entries
            .get(key)
            .is_some_and(|(_, at)| *at <= recorded_at)
        {
            self.entries.remove(key);
        }
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
fn feedback() -> &'static std::sync::Mutex<FeedbackStore> {
    static STORE: std::sync::OnceLock<std::sync::Mutex<FeedbackStore>> = std::sync::OnceLock::new();
    STORE.get_or_init(|| std::sync::Mutex::new(FeedbackStore::default()))
}

#[cfg(any(target_os = "ios", target_os = "android"))]
mod gpui_impl {
    use super::*;
    use gpui::{
        App, InteractiveElement as _, ParentElement as _, SharedString,
        StatefulInteractiveElement as _, Styled as _, div, px, rgb,
    };
    use gpui_component::{
        Icon, IconName,
        button::{Button, ButtonCustomVariant, ButtonVariants as _},
    };

    pub(crate) fn state(key: &str) -> CopyState {
        feedback()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .state_at(key, Instant::now())
    }

    pub(crate) fn copy_text(key: String, text: &str, cx: &mut App) {
        let succeeded = crate::turn_review::write_clipboard(text);
        arcade::haptics::trigger(if succeeded {
            arcade::haptics::Haptic::Light
        } else {
            arcade::haptics::Haptic::Warning
        });
        let outcome = if succeeded {
            CopyState::Copied
        } else {
            CopyState::Failed
        };
        record_feedback(key, outcome, cx);
    }

    pub(crate) fn record_feedback(key: String, outcome: CopyState, cx: &mut App) {
        let now = Instant::now();
        feedback()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .record_at(key.clone(), outcome, now);
        cx.refresh_windows();
        cx.spawn(async move |cx| {
            cx.background_executor().timer(FEEDBACK_FOR).await;
            cx.update(|cx| {
                feedback()
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .expire_at(&key, now);
                cx.refresh_windows();
            });
        })
        .detach();
    }

    /// Subtle copy button with a full 44pt Apple HIG touch target and a crisp
    /// 30pt OX Arcade pill inside. When `corner_aligned` is true (inside
    /// `code_block_actions`), the pill hugs top-right at `ACTIONS_INSET`; when
    /// false (in a header row), it centers vertically.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn copy_pill(
        id: impl Into<gpui::ElementId>,
        palette: Palette,
        surface: u32,
        copy_key: String,
        text: SharedString,
        target_name: &'static str,
        corner_aligned: bool,
        cx: &App,
    ) -> Button {
        let current = state(&copy_key);
        let colors = pill_colors(palette, surface, current);
        let (icon, label, accessibility_label) = match current {
            CopyState::Idle => (IconName::Copy, "Copy", format!("Copy {target_name}")),
            CopyState::Copied => (IconName::Check, "Copied", format!("Copied {target_name}")),
            CopyState::Failed => (
                IconName::Copy,
                "Copy failed",
                format!("Could not copy {target_name}"),
            ),
        };
        action_pill(
            id,
            colors,
            icon,
            label,
            accessibility_label,
            format!("pill-{copy_key}"),
            corner_aligned,
            cx,
        )
        .on_click(move |_, _, cx| {
            copy_text(copy_key.clone(), &text, cx);
        })
    }

    /// Copy without a pill, for the end of a message or beside its label. The
    /// caller adds the tap, so the text is read only when someone copies.
    pub(crate) fn quiet_copy(
        id: impl Into<gpui::ElementId>,
        palette: Palette,
        copy_key: &str,
        label: &'static str,
        target_name: &'static str,
    ) -> Button {
        let (icon, label, spoken, color) = match state(copy_key) {
            CopyState::Idle => (
                IconName::Copy,
                label,
                format!("Copy {target_name}"),
                palette.muted,
            ),
            CopyState::Copied => (
                IconName::Check,
                "Copied",
                format!("Copied {target_name}"),
                palette.success,
            ),
            CopyState::Failed => (
                IconName::Copy,
                "Copy failed",
                format!("Could not copy {target_name}"),
                palette.error,
            ),
        };
        quiet_action(
            id,
            Icon::new(icon).size(px(13.)).text_color(rgb(color)),
            label,
            spoken,
            color,
        )
    }

    pub(crate) fn quiet_action(
        id: impl Into<gpui::ElementId>,
        icon: impl gpui::IntoElement,
        label: &'static str,
        spoken: impl Into<SharedString>,
        color: u32,
    ) -> Button {
        Button::new(id)
            .ghost()
            .compact()
            .flex_shrink_0()
            .min_h(px(arcade::TOUCH_TARGET))
            .min_w(px(arcade::TOUCH_TARGET))
            .px(px(8.))
            .accessibility_label(spoken)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .text_xs()
                    .text_color(rgb(color))
                    .child(icon)
                    .child(label),
            )
    }

    /// The pill and touch target of [`copy_pill`] for another action on the
    /// same card. `group` must be unique among the pills on screen.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn action_pill(
        id: impl Into<gpui::ElementId>,
        colors: PillColors,
        icon: IconName,
        label: &'static str,
        accessibility_label: String,
        group: String,
        corner_aligned: bool,
        cx: &App,
    ) -> Button {
        let group_name = SharedString::from(group);
        let pill = div()
            .id("pill")
            .min_h(px(PILL_HEIGHT))
            .px(px(10.))
            .py(px(4.))
            .rounded(px(arcade::CONTROL_RADIUS))
            .bg(rgb(colors.bg))
            .border_1()
            .border_color(rgb(colors.border))
            .flex()
            .items_center()
            .gap(px(5.))
            .text_xs()
            .text_color(rgb(colors.fg))
            .group_active(group_name.clone(), move |style| {
                style
                    .bg(rgb(colors.active_bg))
                    .border_color(rgb(colors.active_border))
                    .text_color(rgb(colors.active_fg))
            })
            .child(Icon::new(icon).size(px(13.)).text_color(rgb(colors.fg)))
            .child(label);
        let wrapper = if corner_aligned {
            div()
                .min_h(px(arcade::TOUCH_TARGET))
                .min_w(px(arcade::TOUCH_TARGET))
                .flex()
                .items_start()
                .justify_end()
                .pt(px(ACTIONS_INSET))
                .pr(px(ACTIONS_INSET))
                .child(pill)
        } else {
            div()
                .min_h(px(arcade::TOUCH_TARGET))
                .min_w(px(arcade::TOUCH_TARGET))
                .flex()
                .items_center()
                .justify_end()
                .child(pill)
        };
        Button::new(id)
            .custom(ButtonCustomVariant::new(cx))
            .compact()
            .min_h(px(arcade::TOUCH_TARGET))
            .min_w(px(arcade::TOUCH_TARGET))
            .p_0()
            .group(group_name)
            .accessibility_label(accessibility_label)
            .child(wrapper)
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) use gpui_impl::{
    action_pill, copy_pill, copy_text, quiet_action, quiet_copy, record_feedback, state,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_keys_isolate_hosts_threads_items_and_blocks() {
        let code = "echo hello";
        let base = scoped_key("https://a", "t1", "turn-1", "item-1", Some((0, 10)), code);
        assert_eq!(
            base,
            scoped_key("https://a", "t1", "turn-1", "item-1", Some((0, 10)), code)
        );
        assert_ne!(
            base,
            scoped_key("https://b", "t1", "turn-1", "item-1", Some((0, 10)), code)
        );
        assert_ne!(
            base,
            scoped_key("https://a", "t2", "turn-1", "item-1", Some((0, 10)), code)
        );
        assert_ne!(
            base,
            scoped_key("https://a", "t1", "turn-2", "item-1", Some((0, 10)), code)
        );
        assert_ne!(
            base,
            scoped_key("https://a", "t1", "turn-1", "item-2", Some((0, 10)), code)
        );
        assert_ne!(
            base,
            scoped_key("https://a", "t1", "turn-1", "item-1", Some((24, 34)), code)
        );
    }

    #[test]
    fn quote_feedback_is_local_to_the_message_and_independent_of_copy() {
        let item = ox_desk_core::transcript::ItemKey {
            turn: "turn".into(),
            item: "item".into(),
        };
        let key = quote_key("host", "thread", &item);
        let copy = scoped_key(
            "host",
            "thread",
            &item.turn,
            &item.item,
            None,
            crate::conversation_view::CopyPart::Message.key(),
        );
        let mut store = FeedbackStore::default();
        let now = Instant::now();
        store.record_at(key.clone(), CopyState::Copied, now);
        assert_eq!(store.state_at(&copy, now), CopyState::Idle);
        assert_eq!(
            store.state_at(&quote_key("host", "other", &item), now),
            CopyState::Idle
        );
        assert_eq!(store.state_at(&key, now + FEEDBACK_FOR), CopyState::Idle);
    }

    #[test]
    fn feedback_expires_cleanly_and_retains_newer_taps() {
        let mut store = FeedbackStore::default();
        let key = scoped_key("https://a", "t1", "turn-1", "item-1", Some((0, 8)), "ls");
        let other = scoped_key("https://a", "t1", "turn-1", "item-1", Some((12, 20)), "ls");
        let t0 = Instant::now();

        assert_eq!(store.state_at(&key, t0), CopyState::Idle);
        store.record_at(key.clone(), CopyState::Copied, t0);
        assert_eq!(store.state_at(&key, t0), CopyState::Copied);
        assert_eq!(store.state_at(&other, t0), CopyState::Idle);
        assert_eq!(
            store.state_at(&key, t0 + FEEDBACK_FOR - Duration::from_millis(1)),
            CopyState::Copied
        );
        assert_eq!(store.state_at(&key, t0 + FEEDBACK_FOR), CopyState::Idle);

        // A second tap before the first timer fires must survive the first timer's expiry.
        let t1 = t0 + Duration::from_millis(500);
        store.record_at(key.clone(), CopyState::Failed, t1);
        store.expire_at(&key, t0);
        assert_eq!(store.state_at(&key, t1), CopyState::Failed);
        store.expire_at(&key, t1);
        assert_eq!(store.state_at(&key, t1), CopyState::Idle);
    }

    #[test]
    fn mobile_copy_pill_passes_wcag_aa_contrast_and_hig_clearance() {
        for light in [false, true] {
            let p = Palette::house(light);
            for surface in [p.panel, p.nav] {
                for state in [CopyState::Idle, CopyState::Copied, CopyState::Failed] {
                    let colors = pill_colors(p, surface, state);
                    assert!(
                        arcade::contrast(colors.fg, colors.bg) >= 4.5,
                        "rest contrast failed (light={light}, state={state:?})"
                    );
                    assert!(
                        arcade::contrast(colors.active_fg, colors.active_bg) >= 4.5,
                        "active contrast failed (light={light}, state={state:?})"
                    );
                }
            }
        }
        // `gpui-base` places `code_block_actions` 8pt from top; keep the full
        // 44pt touch target clear of line 1 and the visual pill symmetrically framed.
        const ACTIONS_TOP: f32 = 8.;
        const {
            assert!(ACTIONS_TOP + arcade::TOUCH_TARGET < CODE_BLOCK_TOP_PAD);
            assert!(
                CODE_BLOCK_TOP_PAD - (ACTIONS_TOP + ACTIONS_INSET + PILL_HEIGHT)
                    == ACTIONS_TOP + ACTIONS_INSET
            );
        }
    }
}
