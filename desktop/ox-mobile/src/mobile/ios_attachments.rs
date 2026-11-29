use super::{ComposerOwner, Mobile, Screen, button, column};
use crate::image_attachments;
use gpui::{
    Context, IntoElement, ParentElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::{ActiveTheme as _, Disableable as _};
use ox_desk_core::{mentions::ImageInput, store::Connection};
use std::{cell::RefCell, slice};

pub(super) struct Event {
    request: u64,
    result: Result<Option<Vec<u8>>, &'static str>,
}

thread_local! {
    static EVENTS: RefCell<Option<flume::Sender<Event>>> = const { RefCell::new(None) };
}

pub(super) fn events() -> flume::Receiver<Event> {
    let (sender, receiver) = flume::bounded(1);
    EVENTS.with_borrow_mut(|slot| *slot = Some(sender));
    receiver
}

unsafe extern "C" {
    fn ox_mobile_pick_image(
        request: u64,
        budget: usize,
        callback: unsafe extern "C" fn(u64, i32, *const u8, usize),
    );
}

unsafe extern "C" fn receive(request: u64, status: i32, bytes: *const u8, len: usize) {
    let result = match status {
        0 if !bytes.is_null() && len <= image_attachments::MAX_BYTES => {
            // UIKit keeps the coordinated read alive for this callback.
            Ok(Some(unsafe { slice::from_raw_parts(bytes, len) }.to_vec()))
        }
        1 => Ok(None),
        2 => Err("Choose up to four images totaling 6 MiB or less."),
        _ => Err("Could not read this image. Choose a locally available image and try again."),
    };
    EVENTS.with_borrow(|slot| {
        if let Some(sender) = slot {
            let _ = sender.try_send(Event { request, result });
        }
    });
}

#[derive(Default)]
pub(super) struct Picker {
    serial: u64,
    pending: Option<Pending>,
}

struct Pending {
    request: u64,
    composer: Option<u64>,
    pairing: u64,
}

impl Picker {
    pub(super) fn invalidate(&mut self) {
        if let Some(pending) = self.pending.as_mut() {
            // Keep one native picker/read in flight until UIKit reports it.
            pending.composer = None;
        }
    }
}

impl Mobile {
    fn attachment_budget(&self) -> Option<usize> {
        if self.screen != Screen::Conversation
            || self.composer_owner != self.current_composer_owner()
            || !matches!(self.composer_owner, ComposerOwner::Conversation(..))
            || !self.can_submit()
        {
            return None;
        }
        let store = self.store()?;
        let owner = self.owner();
        (store.state() == &Connection::Ready && store.replica_can_attach_image(owner))
            .then(|| image_attachments::remaining(store.draft_images(owner)))
    }

    fn pick_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(budget) = self.attachment_budget().filter(|budget| *budget > 0) else {
            return;
        };
        if self.image_picker.pending.is_some() {
            return;
        }
        self.image_picker.serial = self.image_picker.serial.wrapping_add(1);
        let request = self.image_picker.serial;
        self.image_picker.pending = Some(Pending {
            request,
            composer: Some(self.composer_epoch),
            pairing: self.pairing_epoch,
        });
        self.clear_error();
        window.blur(cx);
        // Presentation and callbacks are dispatched to the UIKit main thread.
        unsafe { ox_mobile_pick_image(request, budget, receive) };
        cx.notify();
    }

    pub(super) fn finish_image_pick(&mut self, event: Event, cx: &mut Context<Self>) {
        let Some(pending) = self.image_picker.pending.as_ref() else {
            return;
        };
        if pending.request != event.request {
            return;
        }
        let pending = self.image_picker.pending.take().unwrap();
        cx.notify();
        if pending.composer != Some(self.composer_epoch) || pending.pairing != self.pairing_epoch {
            return;
        }
        let Some(budget) = self.attachment_budget() else {
            return;
        };
        match event.result.and_then(|bytes| {
            bytes
                .map(|bytes| image_attachments::encode(&bytes, budget))
                .transpose()
        }) {
            Ok(Some(image)) => {
                let owner = self.owner().map(str::to_owned);
                if let Some(store) = self.store_mut() {
                    store.attach_image(owner.as_deref(), image);
                }
            }
            Ok(None) => {}
            Err(message) => self.failure(std::io::Error::other(message), cx),
        }
    }

    pub(super) fn attachment_controls(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if !matches!(self.composer_owner, ComposerOwner::Conversation(..)) {
            return None;
        }
        let store = self.store()?;
        let owner = self.owner();
        let images = store.draft_images(owner);
        let budget = self.attachment_budget();
        if budget.is_none() && images.is_empty() {
            return None;
        }
        let picker_open = self.image_picker.pending.is_some();
        let composer = self.composer_epoch;
        let pairing = self.pairing_epoch;
        Some(
            column()
                .children(images.iter().enumerate().map(|(index, image)| {
                    let kind = match image {
                        ImageInput::Clipboard(mime, _) => {
                            mime.trim_start_matches("image/").to_uppercase()
                        }
                        ImageInput::File(_) => "Image".to_owned(),
                    };
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(format!("Image {} · {kind}", index + 1))
                        .child(
                            button(("remove-attached-image", index), "Remove")
                                .accessibility_label(format!("Remove image {}", index + 1))
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    if app.composer_epoch == composer
                                        && app.pairing_epoch == pairing
                                        && app.composer_owner == app.current_composer_owner()
                                    {
                                        let owner = app.owner().map(str::to_owned);
                                        if let Some(store) = app.store_mut() {
                                            store.remove_image(owner.as_deref(), index);
                                        }
                                        cx.notify();
                                    }
                                })),
                        )
                }))
                .when(budget.is_some(), |view| {
                    view.child(
                        button(
                            "attach-image",
                            if picker_open {
                                "Choosing image…"
                            } else {
                                "Attach image"
                            },
                        )
                        .disabled(picker_open || budget == Some(0))
                        .on_click(cx.listener(|app, _, window, cx| app.pick_image(window, cx))),
                    )
                })
                .when_some(store.image_model_warning(owner), |view, message| {
                    view.child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(message),
                    )
                }),
        )
    }
}
