//! Simulator-only check that deep element trees cannot overflow the main
//! thread's stack.
//!
//! `--stack-stress` replaces the screen body with a tree [`DEPTH`] levels deep.
//! It cycles through every kind of element the screens nest: plain `div`s, the
//! app's `column` and `scroll` containers, gpui-component `Button`, `Switch`
//! and Markdown `TextView`, and a virtualized GPUI `List`. The innermost level
//! is a canvas that reports once it has painted, so the marker proves that
//! layout, prepaint and paint all reached the bottom of the tree.
//!
//! GPUI's `stacker` feature moves `Div` layout, prepaint and paint onto a heap
//! segment when the remaining stack runs low. Without it, this tree overflows
//! the simulator's 512 KiB stack (see `build.sh`). With it but the default
//! segment sizes, Taffy overflows a segment laying out the list's subtree; see
//! `MINIMUM_STACK` in `lib.rs`.

use super::{column, scroll};
use gpui::{
    AnyElement, App, IntoElement, ListAlignment, ListState, ParentElement as _, Styled as _,
    canvas, div, list, px,
};
use gpui_component::{button::Button, switch::Switch, text::TextView};
use std::sync::atomic::{AtomicBool, Ordering};

/// The number of nested levels between the screen body and the innermost canvas.
pub(super) const DEPTH: usize = 1_000;
/// The level that holds the virtualized list; everything below it is built by
/// the list's row callback.
const LIST_LEVEL: usize = DEPTH / 2;

static DREW: AtomicBool = AtomicBool::new(false);

pub(super) fn requested() -> bool {
    std::env::args_os().any(|arg| arg == "--stack-stress")
}

pub(super) fn render(_cx: &App) -> AnyElement {
    let list_state = ListState::new(1, ListAlignment::Top, px(200.));
    let inner = list(list_state, |_, _, _| build(LIST_LEVEL + 1, DEPTH, leaf()))
        .w_full()
        .h(px(400.))
        .into_any_element();
    build(0, LIST_LEVEL, inner)
}

/// Wraps `element` in the levels `from..to`, outermost first. The tree is built
/// from the inside out in a loop, so building it needs no stack of its own.
fn build(from: usize, to: usize, mut element: AnyElement) -> AnyElement {
    for level in (from..to).rev() {
        element = wrap(level, element);
    }
    element
}

fn wrap(level: usize, child: AnyElement) -> AnyElement {
    match level % 6 {
        0 => div().child(child).into_any_element(),
        1 => column().child(child).into_any_element(),
        2 => div()
            .flex()
            .flex_row()
            .min_w_0()
            .child(Switch::new(("stack-stress-switch", level)))
            .child(child)
            .into_any_element(),
        3 => Button::new(("stack-stress-button", level))
            .child(child)
            .into_any_element(),
        4 => column()
            .child(TextView::markdown(
                ("stack-stress-markdown", level),
                "**Deep** `tree`",
            ))
            .child(child)
            .into_any_element(),
        _ => scroll(STACK_STRESS_SCROLL_IDS[level % STACK_STRESS_SCROLL_IDS.len()])
            .child(child)
            .into_any_element(),
    }
}

/// `scroll` takes a static id; siblings never share a parent, so a few suffice.
const STACK_STRESS_SCROLL_IDS: [&str; 2] = ["stack-stress-scroll-a", "stack-stress-scroll-b"];

fn leaf() -> AnyElement {
    canvas(
        |_, _, _| {},
        |_, _, _, _| {
            if !DREW.swap(true, Ordering::Relaxed) {
                eprintln!("OX Mobile stack stress drew {DEPTH} levels");
            }
        },
    )
    .size(px(1.))
    .into_any_element()
}
