//! Secure provider-key entry on iOS.
//!
//! The Rust side schedules a UIKit alert that owns the only editable field and
//! forwards one completion per ticket. The field is secure, ASCII-only and
//! opted out of AutoFill; the key is copied into a `String` for the parent
//! module and is never stored here or written to the Keychain.
#![cfg(target_os = "ios")]

use std::ffi::{CString, c_char};
use std::io;

unsafe extern "C" {
    fn ox_ios_provider_key_present(ticket: u64, title: *const c_char, detail: *const c_char)
    -> i32;
    fn ox_ios_provider_key_dismiss(ticket: u64);
}

/// Show the secure entry dialog. `Ok` means the main queue accepted it; a
/// native presentation failure still arrives through `finish(ticket, None)`.
pub(super) fn present(ticket: u64, title: &str, detail: &str) -> io::Result<()> {
    if ticket == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "A provider key prompt needs a positive ticket.",
        ));
    }
    let title = CString::new(title).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "The prompt title is not text.")
    })?;
    let detail = CString::new(detail).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "The prompt detail is not text.",
        )
    })?;
    // SAFETY: both strings are valid NUL-terminated UTF-8 for this call, and
    // the bridge copies them before returning.
    let scheduled = unsafe { ox_ios_provider_key_present(ticket, title.as_ptr(), detail.as_ptr()) };
    if scheduled == 0 {
        Ok(())
    } else {
        Err(io::Error::other(
            "The provider key prompt could not be scheduled.",
        ))
    }
}

/// Cancel the prompt with this ticket and leave every other prompt alone.
pub(super) fn dismiss(ticket: u64) {
    if ticket == 0 {
        return;
    }
    // SAFETY: the bridge only reads the primitive ticket and dispatches its UI
    // work to the main queue.
    unsafe { ox_ios_provider_key_dismiss(ticket) };
}

/// Called once by `ProviderKeyPrompt.m` when the operator saves or cancels,
/// or when a dismissal or deactivation cancels the ticket. The bytes are valid
/// only during this call.
#[unsafe(no_mangle)]
pub extern "C" fn ox_ios_provider_key_bridge_finish(
    ticket: u64,
    bytes: *const u8,
    length: usize,
    has_value: i32,
) {
    if ticket == 0 {
        return;
    }
    let value = if has_value != 0 && !bytes.is_null() && length > 0 {
        // SAFETY: the Objective-C bridge passes a pointer valid for `length`
        // bytes for the duration of this call, and the text is copied before
        // returning.
        let bytes = unsafe { std::slice::from_raw_parts(bytes, length) };
        std::str::from_utf8(bytes).ok().map(str::to_owned)
    } else {
        None
    };
    super::finish(ticket, value);
}
