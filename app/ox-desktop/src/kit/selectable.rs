//! Plain text and code that can be selected and copied, as replies can.
//!
//! [`text`] is one run, such as a command's output. [`Lines`] is for a block whose lines sit in
//! rows of their own, beside a gutter or over a tint: dragging across the rows selects the
//! lines and copies them with their line breaks and without the gutter.
use crate::appearance::Palette;
use gpui::*;
use gpui_base::{TextSelectionHandle, TextSelectionRegistration, TextSelectionRun};
use std::{cell::RefCell, ops::Range, rc::Rc};

/// Where a surface's plain text sorts when one selection covers several blocks.
#[derive(Clone, Copy)]
#[repr(u64)]
pub enum Surface {
    Transcript = 1 << 40,
    Review = 2 << 40,
    FilePreview = 3 << 40,
}

impl Surface {
    /// The place of `part` within `block`, both counted from the top of the surface.
    pub fn order(self, block: usize, part: usize) -> u64 {
        self as u64 + ((block as u64) << 20) + part as u64
    }
}

pub fn text(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    order: u64,
    highlights: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
) -> SelectableLines {
    let mut lines = Lines::new(id, order);
    let text = lines.line(text).with_highlights(highlights);
    lines.around(text)
}

pub struct Lines {
    id: ElementId,
    order: u64,
    lines: Vec<(SharedString, TextLayout)>,
}

impl Lines {
    pub fn new(id: impl Into<ElementId>, order: u64) -> Self {
        Self {
            id: id.into(),
            order,
            lines: Vec::new(),
        }
    }

    /// The next line, to place in its row.
    pub fn line(&mut self, text: impl Into<SharedString>) -> StyledText {
        let text = text.into();
        let line = StyledText::new(text.clone());
        self.lines.push((text, line.layout().clone()));
        line
    }

    /// Make the lines placed in `content` selectable.
    pub fn around(self, content: impl IntoElement) -> SelectableLines {
        SelectableLines {
            id: self.id,
            order: self.order,
            lines: self.lines,
            content: content.into_any_element(),
        }
    }
}

/// What a block keeps between frames.
#[derive(Clone)]
pub struct Selected {
    handle: TextSelectionHandle,
    focus: FocusHandle,
    copied: Rc<RefCell<String>>,
    _refresh: Rc<Subscription>,
}

impl Selected {
    fn new(window: &Window, cx: &mut App) -> Self {
        let handle = TextSelectionHandle::new("", cx);
        let copied = Rc::<RefCell<String>>::default();
        let copy = copied.clone();
        handle.copy_with(move |_| copy.borrow().clone(), cx);
        // Selecting takes the keyboard, as it does in a reply. A focused terminal would
        // otherwise send the copy shortcut to its shell.
        let focus = cx.focus_handle();
        let focused = focus.clone();
        handle.focus_with(move |window, cx| focused.focus(window, cx), cx);
        Self {
            _refresh: Rc::new(handle.refresh_window_on_change(window, cx)),
            handle,
            focus,
            copied,
        }
    }
}

pub struct SelectableLines {
    id: ElementId,
    order: u64,
    lines: Vec<(SharedString, TextLayout)>,
    content: AnyElement,
}

impl SelectableLines {
    /// Where the first line, or the whole of a single run, was laid out.
    pub fn layout(&self) -> Option<TextLayout> {
        self.lines.first().map(|(_, layout)| layout.clone())
    }
}

impl IntoElement for SelectableLines {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for SelectableLines {
    type RequestLayoutState = Selected;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let state = window.with_element_state(
            id.expect("selectable lines have an element id"),
            |kept: Option<Selected>, window| {
                let kept = kept.unwrap_or_else(|| Selected::new(window, cx));
                (kept.clone(), kept)
            },
        );
        (self.content.request_layout(window, cx), state)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        Selected { handle, focus, .. }: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.set_focus_handle(focus, cx);
        // Behind the content, so that a control in a gutter keeps its clicks.
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        self.content.prepaint(window, cx);
        let registration = TextSelectionRegistration::new(hitbox, bounds)
            .with_document_order(self.order)
            .with_text_bounds(self.lines.iter().map(|(_, line)| line.bounds()).collect())
            .with_rendered_element(handle, window, cx);
        handle.register(registration, window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        Selected { handle, copied, .. }: &mut Self::RequestLayoutState,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.set_key_context("TextView".try_into().expect("a plain key context"));
        self.content.paint(window, cx);
        let runs: Vec<_> = self
            .lines
            .iter()
            .enumerate()
            .map(|(order, (text, line))| {
                TextSelectionRun::new(text.clone(), line.clone(), line.bounds())
                    .with_document_order(order as u64)
            })
            .collect();
        let selection = handle.update_runs(&runs, cx);
        // Over the content, because the rows bring backgrounds of their own.
        let color = rgb(Palette::get(cx).accent).alpha(0.3);
        for ((_, line), range) in self.lines.iter().zip(selection.ranges()) {
            for bounds in range
                .iter()
                .flat_map(|range| selected_rows(line, range.clone()))
            {
                window.paint_quad(fill(bounds, color));
            }
        }
        *copied.borrow_mut() = copy(
            self.lines.iter().map(|(text, _)| text.as_ref()),
            selection.ranges(),
        );
    }
}

/// The boxes that cover `range` of a line, one for each row it wraps to.
fn selected_rows(line: &TextLayout, range: Range<usize>) -> Vec<Bounds<Pixels>> {
    let (Some(start), Some(end)) = (
        line.position_for_index(range.start),
        line.position_for_index(range.end),
    ) else {
        return Vec::new();
    };
    let (bounds, height) = (line.bounds(), line.line_height());
    let row = |left, right, top| Bounds::from_corners(point(left, top), point(right, top + height));
    if start.y == end.y {
        return vec![row(start.x, end.x, start.y)];
    }
    let mut rows = vec![row(start.x, bounds.right(), start.y)];
    if end.y > start.y + height {
        rows.push(Bounds::from_corners(
            point(bounds.left(), start.y + height),
            point(bounds.right(), end.y),
        ));
    }
    rows.push(row(bounds.left(), end.x, end.y));
    rows
}

/// The selected part of `lines`. A blank line has nothing to select, so one between two
/// selected lines counts as selected.
fn copy<'a>(lines: impl Iterator<Item = &'a str>, selected: &[Option<Range<usize>>]) -> String {
    let (Some(first), Some(last)) = (
        selected.iter().position(Option::is_some),
        selected.iter().rposition(Option::is_some),
    ) else {
        return String::new();
    };
    lines
        .zip(selected)
        .skip(first)
        .take(last + 1 - first)
        .map(|(line, range)| range.clone().map_or("", |range| &line[range]))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::{Range, Surface, copy};

    #[test]
    fn lines_copy_with_their_breaks_and_the_blank_lines_between_them() {
        let lines = ["fn a() {", "", "    b();", "}"];
        let copied = |selected: &[Option<Range<usize>>]| copy(lines.iter().copied(), selected);
        assert_eq!(
            copied(&[Some(3..8), None, Some(0..8), None]),
            "a() {\n\n    b();"
        );
        assert_eq!(copied(&[None, None, Some(4..5), None]), "b");
        assert_eq!(copied(&[None, None, None, None]), "");
    }

    #[test]
    fn blocks_sort_by_surface_then_block_then_part() {
        let order = [
            Surface::Transcript.order(0, 7),
            Surface::Transcript.order(1, 0),
            Surface::Review.order(0, 0),
            Surface::FilePreview.order(0, 0),
        ];
        assert!(order.is_sorted());
    }
}
