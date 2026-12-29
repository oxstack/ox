//! Variable-height lists with a scrolling header and footer.
use std::cell::Cell;

use gpui::{
    AnyElement, App, FocusHandle, IntoElement as _, List, ListAlignment, ListState,
    ParentElement as _, Styled as _, Window, div, list, px,
};

thread_local! {
    static GUTTER: Cell<f32> = const { Cell::new(0.) };
}

/// Record the gutter of the frame being built, for the scrolling containers
/// that reach across it.
pub(super) fn set_gutter(gutter: f32) {
    GUTTER.set(gutter);
}

/// A scrolling container spans the gutters and pads its content back into the
/// column, so a drag beside the column still scrolls it.
pub(super) fn across_gutters<E: gpui::Styled>(element: E) -> E {
    let gutter = GUTTER.get();
    if gutter > 0. {
        element.mx(px(-gutter)).px(px(gutter))
    } else {
        element
    }
}

/// GPUI measures each virtual row as a separate layout root. Give it the
/// list's content width so cards stretch and text wraps or truncates inside.
pub(crate) fn mobile_list(
    state: ListState,
    mut render_row: impl FnMut(usize, &mut Window, &mut App) -> AnyElement + 'static,
) -> List {
    across_gutters(list(state, move |index, window, cx| {
        let row = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .child(render_row(index, window, cx));
        #[cfg(all(target_os = "ios", target_abi = "sim"))]
        let row = super::scroll_test::observe_active_row(
            index,
            super::alignment_test::observe(index, row),
        );
        row.into_any_element()
    }))
    .min_w_0()
    .min_h_0()
    .flex_1()
}

pub(crate) struct ScrollRows<K> {
    pub(crate) list: ListState,
    keys: Vec<K>,
}

impl<K: Eq> ScrollRows<K> {
    pub(crate) fn new(header_focus: Option<FocusHandle>) -> Self {
        let list = ListState::new(1, ListAlignment::Top, px(200.));
        // Keeping the focus handle lets GPUI retain a focused search field
        // even if the header has scrolled out of view.
        list.splice_focusable(0..0, [header_focus]);
        Self {
            list,
            keys: Vec::new(),
        }
    }

    pub(crate) fn replace(&mut self, keys: Vec<K>) {
        let prefix = self
            .keys
            .iter()
            .zip(&keys)
            .take_while(|(a, b)| a == b)
            .count();
        if prefix == self.keys.len() && prefix == keys.len() {
            return;
        }
        let suffix = self.keys[prefix..]
            .iter()
            .rev()
            .zip(keys[prefix..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let changed = prefix + 1..self.keys.len() - suffix + 1;
        let mut position = self.list.logical_scroll_top();
        let new_index = changed
            .contains(&position.item_ix)
            .then(|| &self.keys[position.item_ix - 1])
            .and_then(|key| keys.iter().position(|candidate| candidate == key));

        // Keep measurements and the current offset for unchanged rows.
        // When a live update moves the top row, follow its identity.
        self.list.splice(changed, keys.len() - prefix - suffix);
        if let Some(index) = new_index {
            position.item_ix = index + 1;
            self.list.scroll_to(position);
        }
        self.keys = keys;
    }

    pub(crate) fn scroll_to_start(&self) {
        self.list.scroll_to(gpui::ListOffset {
            item_ix: 0,
            offset_in_item: px(0.),
        });
    }
}

impl<K: Eq> Default for ScrollRows<K> {
    fn default() -> Self {
        Self::new(None)
    }
}
