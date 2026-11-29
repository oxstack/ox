use ox_host_web::client::Invitation;
use std::{cell::RefCell, slice};

pub(crate) enum Event {
    Code(String),
    Cancelled,
    Denied,
    Unavailable,
    Failed(String),
}

thread_local! {
    static EVENTS: RefCell<Option<flume::Sender<Event>>> = const { RefCell::new(None) };
}

pub(crate) fn events() -> flume::Receiver<Event> {
    let (sender, receiver) = flume::unbounded();
    EVENTS.with_borrow_mut(|slot| *slot = Some(sender));
    receiver
}

pub(crate) fn start() {
    // Presentation and its callback are dispatched on the UIKit main thread.
    unsafe { ox_qr_scan_start(receive) }
}

unsafe fn copy_text(payload: *const u8, len: usize) -> Option<String> {
    if payload.is_null() || len == 0 {
        return None;
    }
    // The scanner keeps these UTF-8 bytes alive for the C call.
    let bytes = unsafe { slice::from_raw_parts(payload, len) };
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ox_mobile_is_pairing_qr(payload: *const u8, len: usize) -> bool {
    unsafe { copy_text(payload, len) }.is_some_and(|text| {
        text.starts_with("https://")
            && text.contains("#pair=")
            && Invitation::parse(&text, "").is_ok()
    })
}

unsafe extern "C" fn receive(result: i32, payload: *const u8, len: usize) {
    let text = unsafe { copy_text(payload, len) };
    let event = match result {
        0 => match text {
            Some(code) => Event::Code(code),
            None => Event::Failed("The camera returned an empty QR code.".into()),
        },
        1 => Event::Cancelled,
        2 => Event::Denied,
        3 => Event::Unavailable,
        _ => Event::Failed(text.unwrap_or_else(|| {
            "The pairing camera cannot open right now. Paste the pairing link instead.".into()
        })),
    };
    EVENTS.with_borrow(|slot| {
        if let Some(sender) = slot {
            let _ = sender.send(event);
        }
    });
}

unsafe extern "C" {
    fn ox_qr_scan_start(callback: unsafe extern "C" fn(i32, *const u8, usize));
}
