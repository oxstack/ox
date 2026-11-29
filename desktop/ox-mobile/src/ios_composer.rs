use ox_desk_core::slash::Suggestion;
use std::{cell::RefCell, slice};

pub(crate) struct Event {
    pub epoch: u64,
    pub revision: u64,
    pub action: Action,
}

pub(crate) enum Action {
    Edit(String),
    Submit(String),
    Stop,
}

#[derive(PartialEq, Eq)]
pub(crate) struct Controls {
    pub visible: bool,
    pub conversation: bool,
    pub can_submit: bool,
    pub running: bool,
}

struct Presentation {
    epoch: u64,
    revision: u64,
    controls: Controls,
    text: String,
    suggestions: Vec<(String, String)>,
}

thread_local! {
    static PRESENTATION: RefCell<Option<Presentation>> = const { RefCell::new(None) };
    static EVENTS: RefCell<Option<flume::Sender<Event>>> = const { RefCell::new(None) };
}

pub(crate) fn events() -> flume::Receiver<Event> {
    PRESENTATION.with_borrow_mut(|presentation| *presentation = None);
    let (sender, receiver) = flume::unbounded();
    EVENTS.with(|events| events.replace(Some(sender)));
    receiver
}

unsafe extern "C" {
    fn ox_ios_show_composer(
        epoch: u64,
        revision: u64,
        visible: bool,
        conversation: bool,
        can_submit: bool,
        running: bool,
        text: *const u8,
        text_len: usize,
        suggestions: *const FfiSuggestion,
        suggestion_count: usize,
    );
}

/// One row handed to UIKit: the exact command a tap inserts, and its label.
#[repr(C)]
struct FfiSuggestion {
    command: *const u8,
    command_len: usize,
    label: *const u8,
    label_len: usize,
}

pub(crate) fn show(
    epoch: u64,
    revision: u64,
    controls: Controls,
    text: &str,
    suggestions: &[Suggestion],
) {
    let rows: Vec<(String, String)> = suggestions
        .iter()
        .map(|row| (row.command.clone(), row.label.clone()))
        .collect();
    PRESENTATION.with_borrow_mut(|previous| {
        if previous.as_ref().is_some_and(|view| {
            view.epoch == epoch
                && view.revision == revision
                && view.controls == controls
                && view.text == text
                && view.suggestions == rows
        }) {
            return;
        }
        let wire: Vec<FfiSuggestion> = suggestions
            .iter()
            .map(|row| FfiSuggestion {
                command: row.command.as_ptr(),
                command_len: row.command.len(),
                label: row.label.as_ptr(),
                label_len: row.label.len(),
            })
            .collect();
        // UIKit copies the text during this call and applies it after GPUI has
        // left its render pass. Both views run on the UIKit main thread.
        unsafe {
            ox_ios_show_composer(
                epoch,
                revision,
                controls.visible,
                controls.conversation,
                controls.can_submit,
                controls.running,
                text.as_ptr(),
                text.len(),
                if wire.is_empty() {
                    std::ptr::null()
                } else {
                    wire.as_ptr()
                },
                wire.len(),
            )
        };
        *previous = Some(Presentation {
            epoch,
            revision,
            controls,
            text: text.to_owned(),
            suggestions: rows,
        });
    });
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ox_mobile_composer_event(
    epoch: u64,
    revision: u64,
    kind: u32,
    bytes: *const u8,
    len: usize,
) {
    let action = match kind {
        0 | 1 => {
            let text = if len == 0 {
                String::new()
            } else {
                // UIKit owns these UTF-8 bytes and keeps them alive until we return.
                let bytes = unsafe { slice::from_raw_parts(bytes, len) };
                let Ok(text) = std::str::from_utf8(bytes) else {
                    return;
                };
                text.to_owned()
            };
            if kind == 0 {
                Action::Edit(text)
            } else {
                Action::Submit(text)
            }
        }
        2 => Action::Stop,
        _ => return,
    };
    EVENTS.with_borrow(|events| {
        if let Some(sender) = events {
            let _ = sender.send(Event {
                epoch,
                revision,
                action,
            });
        }
    });
}
