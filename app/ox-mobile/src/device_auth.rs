//! Device-owner authentication. Results stay on the phone.

use std::io;

#[cfg(target_os = "ios")]
pub(crate) const METHOD: &str = "Face ID or passcode";
#[cfg(target_os = "android")]
pub(crate) const METHOD: &str = "device lock";

#[derive(Clone, Copy)]
pub(crate) enum Reason {
    OpenTerminal = 0,
    ChangeTerminalProtection = 1,
    SendSelectedKeys = 2,
    ChangeKeyTransferProtection = 3,
}

#[derive(Clone, Copy)]
pub(crate) enum Outcome {
    Allowed,
    Cancelled,
    Unavailable,
    Denied,
}

impl Outcome {
    pub(crate) fn error(self) -> Option<&'static str> {
        match self {
            Self::Allowed | Self::Cancelled => None,
            Self::Unavailable => Some(unavailable_message()),
            Self::Denied => Some("Device authentication failed. Try again."),
        }
    }
}

#[cfg(target_os = "ios")]
fn unavailable_message() -> &'static str {
    "Set a device passcode in iOS Settings to use device protection."
}

#[cfg(target_os = "android")]
fn unavailable_message() -> &'static str {
    "Set a screen lock in Android Settings to use device protection."
}

#[derive(Clone, Copy)]
pub(crate) enum Protection {
    Terminal,
    KeyTransfer,
}

impl Protection {
    pub(crate) fn required(self) -> bool {
        platform::required(self)
    }

    pub(crate) fn set(self, required: bool) -> io::Result<()> {
        platform::set_required(self, required)
    }

    pub(crate) fn change_reason(self) -> Reason {
        match self {
            Self::Terminal => Reason::ChangeTerminalProtection,
            Self::KeyTransfer => Reason::ChangeKeyTransferProtection,
        }
    }
}

pub(crate) fn authenticate(reason: Reason) -> impl Future<Output = Outcome> {
    let response = platform::authenticate(reason as i32);
    async move {
        match response.recv_async().await {
            Ok(0) => Outcome::Allowed,
            Ok(1) => Outcome::Cancelled,
            Ok(2) => Outcome::Unavailable,
            _ => Outcome::Denied,
        }
    }
}

#[cfg(target_os = "ios")]
mod platform {
    use super::Protection;
    use std::{ffi::c_void, io};

    unsafe extern "C" {
        fn ox_terminal_auth_required() -> bool;
        fn ox_terminal_auth_set_required(required: bool);
        fn ox_key_transfer_auth_required() -> bool;
        fn ox_key_transfer_auth_set_required(required: bool);
        fn ox_device_authenticate(
            reason: i32,
            context: *mut c_void,
            reply: extern "C" fn(*mut c_void, i32),
        );
    }

    pub(super) fn required(protection: Protection) -> bool {
        unsafe {
            match protection {
                Protection::Terminal => ox_terminal_auth_required(),
                Protection::KeyTransfer => ox_key_transfer_auth_required(),
            }
        }
    }

    pub(super) fn set_required(protection: Protection, required: bool) -> io::Result<()> {
        unsafe {
            match protection {
                Protection::Terminal => ox_terminal_auth_set_required(required),
                Protection::KeyTransfer => ox_key_transfer_auth_set_required(required),
            }
        }
        Ok(())
    }

    pub(super) fn authenticate(reason: i32) -> flume::Receiver<i32> {
        let (reply, outcome) = flume::bounded(1);
        // UIKit transfers this box to its single terminal callback, even if
        // the view is gone by the time the system prompt finishes.
        let context = Box::into_raw(Box::new(reply)).cast();
        unsafe { ox_device_authenticate(reason, context, completed) };
        outcome
    }

    extern "C" fn completed(context: *mut c_void, result: i32) {
        let reply = unsafe { Box::from_raw(context.cast::<flume::Sender<i32>>()) };
        let _ = reply.try_send(result);
    }
}

#[cfg(target_os = "android")]
mod platform {
    use super::Protection;
    use std::{
        fs, io,
        path::PathBuf,
        sync::atomic::{AtomicU8, Ordering},
    };

    // 0 = uncached, 1 = false, 2 = true.
    static TERMINAL_REQUIRED: AtomicU8 = AtomicU8::new(0);
    static KEY_TRANSFER_REQUIRED: AtomicU8 = AtomicU8::new(0);

    fn cache_slot(protection: Protection) -> &'static AtomicU8 {
        match protection {
            Protection::Terminal => &TERMINAL_REQUIRED,
            Protection::KeyTransfer => &KEY_TRANSFER_REQUIRED,
        }
    }

    fn path(protection: Protection) -> io::Result<PathBuf> {
        let name = match protection {
            Protection::Terminal => "phone-terminal-protection.json",
            Protection::KeyTransfer => "phone-key-transfer-protection.json",
        };
        crate::storage::path(name)
    }

    pub(super) fn required(protection: Protection) -> bool {
        let slot = cache_slot(protection);
        match slot.load(Ordering::Acquire) {
            1 => return false,
            2 => return true,
            _ => {}
        }
        // Existing installs start with both options off. An unreadable or
        // corrupt stored preference must not silently remove a protection.
        let (value, cacheable) = match path(protection).and_then(fs::read) {
            Ok(data) => match serde_json::from_slice::<bool>(&data) {
                Ok(v) => (v, true),
                Err(_) => (true, false),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => (false, true),
            Err(_) => (true, false),
        };
        if cacheable {
            slot.store(if value { 2 } else { 1 }, Ordering::Release);
        }
        value
    }

    pub(super) fn set_required(protection: Protection, required: bool) -> io::Result<()> {
        ox_desk_core::state_file::write_json(&path(protection)?, &required)?;
        cache_slot(protection).store(if required { 2 } else { 1 }, Ordering::Release);
        Ok(())
    }

    pub(super) use crate::android_device_prompt::authenticate;
}
