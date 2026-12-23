//! Files dragged from another application onto one part of a window.
use gpui::{prelude::*, *};
use std::path::PathBuf;

/// A view that takes files dropped on the element wrapped by [`target`].
pub trait FileDrop: Sized + 'static {
    /// Files held over the target. Kept by the view so it can draw the highlight.
    fn held_files(&mut self) -> &mut Option<Vec<PathBuf>>;
    /// Whether this point takes a drop now. A target can leave out an area inside it that
    /// has its own.
    fn takes_files_at(&self, position: Point<Pixels>) -> bool;
    fn drop_files(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>);
}

pub fn target<V: FileDrop, E: InteractiveElement + ParentElement + Styled>(
    element: E,
    cx: &mut Context<V>,
) -> E {
    let view = cx.weak_entity();
    element
        .relative()
        .on_drag_move::<ExternalPaths>(cx.listener(
            |view, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                let position = event.event.position;
                let held = (event.bounds.contains(&position) && view.takes_files_at(position))
                    .then(|| event.drag(cx).paths().to_vec());
                if *view.held_files() != held {
                    *view.held_files() = held;
                    cx.notify();
                }
            },
        ))
        .on_drop(cx.listener(|view, paths: &ExternalPaths, window, cx| {
            *view.held_files() = None;
            if view.takes_files_at(window.mouse_position()) {
                view.drop_files(paths.paths().to_vec(), window, cx);
            }
            cx.notify();
        }))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let view = view.clone();
                    // A native Wayland drag can release over the surface without a regular
                    // wl_pointer enter. The file-drag coordinates still identify the target.
                    window.on_mouse_event(move |up: &MouseUpEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture
                            || up.button != MouseButton::Left
                            || !bounds.contains(&up.position)
                            || !cx.has_active_drag()
                        {
                            return;
                        }
                        let _ = view.update(cx, |view, cx| {
                            if !view.takes_files_at(up.position) {
                                return;
                            }
                            if let Some(paths) = view.held_files().take() {
                                cx.stop_active_drag(window);
                                view.drop_files(paths, window, cx);
                                cx.stop_propagation();
                                cx.notify();
                            }
                        });
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
}
