//! iOS device-owner authentication. Results are local and never sent to the host.

use std::ffi::c_void;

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
            Self::Unavailable => {
                Some("Set a device passcode in iOS Settings to use device protection.")
            }
            Self::Denied => Some("Device authentication failed. Try again."),
        }
    }
}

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

pub(crate) fn required_for_terminal() -> bool {
    unsafe { ox_terminal_auth_required() }
}

#[derive(Clone, Copy)]
pub(crate) enum Protection {
    Terminal,
    KeyTransfer,
}

impl Protection {
    pub(crate) fn required(self) -> bool {
        match self {
            Self::Terminal => required_for_terminal(),
            Self::KeyTransfer => unsafe { ox_key_transfer_auth_required() },
        }
    }

    pub(crate) fn set(self, required: bool) {
        match self {
            Self::Terminal => unsafe { ox_terminal_auth_set_required(required) },
            Self::KeyTransfer => unsafe { ox_key_transfer_auth_set_required(required) },
        }
    }

    pub(crate) fn change_reason(self) -> Reason {
        match self {
            Self::Terminal => Reason::ChangeTerminalProtection,
            Self::KeyTransfer => Reason::ChangeKeyTransferProtection,
        }
    }
}

pub(crate) fn authenticate(reason: Reason) -> flume::Receiver<Outcome> {
    let (reply, outcome) = flume::bounded(1);
    // The iOS bridge transfers this box to its single terminal callback. It
    // still sends and frees it if the view already dropped its receiver.
    let context = Box::into_raw(Box::new(reply)).cast();
    unsafe { ox_device_authenticate(reason as i32, context, completed) };
    outcome
}

extern "C" fn completed(context: *mut c_void, result: i32) {
    let reply = unsafe { Box::from_raw(context.cast::<flume::Sender<Outcome>>()) };
    let outcome = match result {
        0 => Outcome::Allowed,
        1 => Outcome::Cancelled,
        2 => Outcome::Unavailable,
        _ => Outcome::Denied,
    };
    let _ = reply.try_send(outcome);
}
