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
    Attach(crate::mobile::attachment_picker::Source),
    ReadTranscript,
    PasteText(String),
    /// The encoded image UIKit read from the clipboard, or why there is none.
    PasteImage(Result<Vec<u8>, &'static str>),
    /// The editor of a terminal's compose line took the keyboard.
    Focus,
    /// Return in an empty compose line.
    Return,
    /// Backspace in an empty compose line.
    Backspace,
    /// The UIKit editor's selection together with the exact draft it sits in.
    /// `caret` is a collapsed insertion point in UTF-8 bytes, or `None` for a
    /// multi-character or otherwise unusable selection.
    Select {
        text: String,
        caret: Option<usize>,
    },
}

#[derive(PartialEq, Eq)]
pub(crate) struct Controls {
    pub visible: bool,
    pub conversation: bool,
    /// The compose line of a terminal: the conversation's editor without its
    /// attachments and turn controls.
    pub terminal: bool,
    pub can_submit: bool,
    pub running: bool,
    pub queue_next: bool,
    pub editing: bool,
    pub can_attach_file: bool,
    pub enter_sends: bool,
    pub attachments: bool,
    pub can_attach: bool,
    pub can_read_transcript: bool,
}

struct Presentation {
    epoch: u64,
    revision: u64,
    controls: Controls,
    text: String,
    suggestions: Vec<PresentationRow>,
}

type PresentationRow = (String, String, String, Option<Mention>);

/// The UTF-16 carets a file row is checked and applied with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Mention {
    /// The collapsed caret the row was computed for.
    pub(crate) caret: usize,
    /// The caret after the inserted tag and its trailing space.
    pub(crate) caret_after: usize,
}

/// One row handed to UIKit. A command row inserts `command` as the whole
/// draft. A file row shows `path` and, when tapped, replaces the draft with
/// the exact text in `insert` (the token replaced, nothing else touched).
pub(crate) struct Suggestion {
    pub(crate) command: String,
    pub(crate) label: String,
    pub(crate) insert: String,
    /// `Some` only for a file row; the UTF-16 carets the tap check and the
    /// caret afterwards use.
    pub(crate) mention: Option<Mention>,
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
        terminal: bool,
        can_submit: bool,
        running: bool,
        queue_next: bool,
        editing: bool,
        can_attach_file: bool,
        enter_sends: bool,
        attachments: bool,
        can_attach: bool,
        can_read_transcript: bool,
        text: *const u8,
        text_len: usize,
        suggestions: *const FfiSuggestion,
        suggestion_count: usize,
    );
    fn ox_ios_show_transcript(epoch: u64, rows: *const TranscriptRow, count: usize, limited: bool);
}

#[repr(C)]
struct TranscriptRow {
    text: *const u8,
    len: usize,
}

pub(crate) fn show_transcript(epoch: u64, snapshot: crate::native_transcript::Snapshot) {
    let rows: Vec<_> = snapshot
        .messages
        .iter()
        .map(|text| TranscriptRow {
            text: text.as_ptr(),
            len: text.len(),
        })
        .collect();
    // UIKit copies the rows before returning and checks the composer epoch
    // again when it presents the reader on the main queue.
    unsafe { ox_ios_show_transcript(epoch, rows.as_ptr(), rows.len(), snapshot.limited) };
}

#[repr(C)]
struct FfiSuggestion {
    command: *const u8,
    command_len: usize,
    label: *const u8,
    label_len: usize,
    insert: *const u8,
    insert_len: usize,
    has_caret: bool,
    caret: usize,
    caret_after: usize,
}

pub(crate) fn show(
    epoch: u64,
    revision: u64,
    controls: Controls,
    text: &str,
    suggestions: &[Suggestion],
) {
    PRESENTATION.with_borrow_mut(|previous| {
        if previous.as_ref().is_some_and(|view| {
            view.epoch == epoch
                && view.revision == revision
                && view.controls == controls
                && view.text == text
                && view.suggestions.len() == suggestions.len()
                && view.suggestions.iter().zip(suggestions).all(|(a, b)| {
                    a.0 == b.command && a.1 == b.label && a.2 == b.insert && a.3 == b.mention
                })
        }) {
            return;
        }
        let rows: Vec<PresentationRow> = suggestions
            .iter()
            .map(|row| {
                (
                    row.command.clone(),
                    row.label.clone(),
                    row.insert.clone(),
                    row.mention,
                )
            })
            .collect();
        let wire: Vec<FfiSuggestion> = suggestions
            .iter()
            .map(|row| FfiSuggestion {
                command: row.command.as_ptr(),
                command_len: row.command.len(),
                label: row.label.as_ptr(),
                label_len: row.label.len(),
                insert: if row.insert.is_empty() {
                    std::ptr::null()
                } else {
                    row.insert.as_ptr()
                },
                insert_len: row.insert.len(),
                has_caret: row.mention.is_some(),
                caret: row.mention.map_or(0, |mention| mention.caret),
                caret_after: row.mention.map_or(0, |mention| mention.caret_after),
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
                controls.terminal,
                controls.can_submit,
                controls.running,
                controls.queue_next,
                controls.editing,
                controls.can_attach_file,
                controls.enter_sends,
                controls.attachments,
                controls.can_attach,
                controls.can_read_transcript,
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

/// The editor's current selection. UIKit sends the exact text it shows and the
/// UTF-16 range, so a report from before a store change is recognised and
/// dropped instead of binding a stale caret to a newer draft.
#[unsafe(no_mangle)]
unsafe extern "C" fn ox_mobile_composer_selection(
    epoch: u64,
    revision: u64,
    bytes: *const u8,
    len: usize,
    location: usize,
    length: usize,
) {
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
    let caret = crate::composer_caret::caret(&text, location, length);
    EVENTS.with_borrow(|events| {
        if let Some(sender) = events {
            let _ = sender.send(Event {
                epoch,
                revision,
                action: Action::Select { text, caret },
            });
        }
    });
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ox_mobile_composer_paste_image(
    epoch: u64,
    revision: u64,
    bytes: *const u8,
    len: usize,
) {
    let image = if len == 0 {
        Err("Could not read the copied image. Try copying it again.")
    } else if len > crate::image_attachments::MAX_BYTES {
        Err(crate::image_attachments::LIMIT_MESSAGE)
    } else {
        // UIKit owns these bytes and keeps them alive until we return.
        Ok(unsafe { slice::from_raw_parts(bytes, len) }.to_vec())
    };
    EVENTS.with_borrow(|events| {
        if let Some(sender) = events {
            let _ = sender.send(Event {
                epoch,
                revision,
                action: Action::PasteImage(image),
            });
        }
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
        0 | 1 | 9 => {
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
            if kind == 9 {
                Action::PasteText(text)
            } else if kind == 0 {
                Action::Edit(text)
            } else {
                Action::Submit(text)
            }
        }
        2 => Action::Stop,
        3 => Action::Attach(crate::mobile::attachment_picker::Source::Files),
        4 => Action::Attach(crate::mobile::attachment_picker::Source::Photos),
        5 => Action::ReadTranscript,
        6 => Action::Focus,
        7 => Action::Return,
        8 => Action::Backspace,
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
