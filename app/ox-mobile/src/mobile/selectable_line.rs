//! One line of a file, selectable together with the lines around it.
use gpui::{
    App, Bounds, Element, ElementId, GlobalElementId, HitboxBehavior, InspectorElementId,
    IntoElement, LayoutId, Pixels, SharedString, StyledText, Subscription, TextLayout, Window,
    fill, point, px, size,
};
use gpui_base::{
    TextSelectionHandle, TextSelectionRegistration, TextSelectionRun, TouchHandleLayout,
};
use std::{cell::Cell, ops::Range, rc::Rc};

/// Lines copy with one line break between them, which text views do not do.
/// Unlike `gpui_base::SelectableText` it reports where its selection ends, so
/// a long press gets handles and the Copy menu. Its `order` is not comparable
/// with text views: do not mix the two on one screen.
pub(crate) struct SelectableLine {
    id: ElementId,
    text: SharedString,
    styled: StyledText,
    order: u64,
}

pub(crate) fn selectable_line(
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
    order: u64,
) -> SelectableLine {
    let text = text.into();
    SelectableLine {
        id: ElementId::Name(id.into()),
        styled: StyledText::new(text.clone()),
        text,
        order,
    }
}

/// The carets at the two ends of what is selected here.
type Ends = Option<(Bounds<Pixels>, Bounds<Pixels>)>;

/// Kept between frames; a drag changes the selection without a frame of its own.
struct Retained {
    selection: Selection,
    _refresh: Subscription,
}

#[derive(Clone)]
pub(crate) struct Selection {
    handle: TextSelectionHandle,
    /// The ends as last reported.
    ends: Rc<Cell<Ends>>,
}

pub(crate) struct Prepainted {
    ends: Ends,
    handles: TouchHandleLayout,
}

fn caret(layout: &TextLayout, index: usize) -> Option<Bounds<Pixels>> {
    Some(Bounds::new(
        layout.position_for_index(index)?,
        size(px(0.), layout.line_height()),
    ))
}

impl SelectableLine {
    pub(crate) fn with_highlights(
        mut self,
        highlights: impl IntoIterator<Item = (Range<usize>, gpui::HighlightStyle)>,
    ) -> Self {
        self.styled = self.styled.with_highlights(highlights);
        self
    }
}

impl IntoElement for SelectableLine {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for SelectableLine {
    type RequestLayoutState = Selection;
    type PrepaintState = Prepainted;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let selection = window.with_element_state(
            id.expect("a selectable line has an id"),
            |retained: Option<Retained>, window| {
                let retained = retained.unwrap_or_else(|| {
                    let handle = TextSelectionHandle::new(self.text.clone(), cx);
                    let _refresh = handle.refresh_window_on_change(window, cx);
                    Retained {
                        selection: Selection {
                            handle,
                            ends: Rc::default(),
                        },
                        _refresh,
                    }
                });
                (retained.selection.clone(), retained)
            },
        );
        let (layout, ()) = self.styled.request_layout(id, inspector, window, cx);
        (layout, selection)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        selection: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Prepainted {
        self.styled
            .prepaint(id, inspector, bounds, &mut (), window, cx);
        let layout = self.styled.layout().clone();
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let register = |window: &mut Window, cx: &mut App| {
            let registration = TextSelectionRegistration::new(hitbox.clone(), bounds)
                .with_document_order(self.order)
                .with_text_bounds(vec![bounds])
                .with_rendered_element(&selection.handle, window, cx);
            let registration = match selection.ends.get() {
                Some((start, end)) => registration.with_selection_edges(start, end),
                None => registration,
            };
            selection.handle.register(registration, window, cx);
        };
        // Registering updates this line's part of the selection, and every line
        // needs its ends before any line paints. Reporting other ends asks for
        // another frame, so the first report repeats the last ones.
        register(window, cx);
        let run = TextSelectionRun::new(self.text.clone(), layout.clone(), bounds)
            .with_document_order(self.order);
        let ends = selection
            .handle
            .update_runs(&[run], cx)
            .ranges()
            .first()
            .and_then(Option::as_ref)
            .and_then(|range: &Range<usize>| {
                caret(&layout, range.start).zip(caret(&layout, range.end))
            });
        if selection.ends.replace(ends) != ends {
            register(window, cx);
        }
        Prepainted {
            ends,
            handles: selection.handle.prepaint_touch_handles(window, cx),
        }
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        selection: &mut Self::RequestLayoutState,
        prepainted: &mut Prepainted,
        window: &mut Window,
        cx: &mut App,
    ) {
        let layout = self.styled.layout().clone();
        let color = gpui_base::Theme::global(cx).tokens.colors.selection;
        if let Some((start, end)) = prepainted.ends {
            // A wrapped line fills each row between its two ends.
            let mut top = start.top();
            while top <= end.top() {
                let left = if top == start.top() {
                    start.left()
                } else {
                    bounds.left()
                };
                let last = top + layout.line_height() > end.top();
                let right = if last { end.left() } else { bounds.right() };
                window.paint_quad(fill(
                    Bounds::from_corners(
                        point(left, top),
                        point(right, top + layout.line_height()),
                    ),
                    color,
                ));
                top += layout.line_height();
            }
        }
        self.styled
            .paint(id, inspector, bounds, &mut (), &mut (), window, cx);
        selection
            .handle
            .paint_touch_handles(&prepainted.handles, color.alpha(1.), window, cx);
    }
}
