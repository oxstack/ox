//! Android camera pairing bridge.
//!
//! The camera itself lives in `dev.ox.mobile.OXQrScannerActivity`. That Activity
//! copies the bounded luminance plane of each Camera2 frame and calls
//! [`Java_dev_ox_mobile_OXQrScannerActivity_nativeScanFrame`], which decodes it
//! with `quircs` and applies the shared OX invitation gate before returning the
//! text. The Activity blocks this module's worker until it reports exactly one
//! result, mirroring how the iOS adapter presents one scanner and one callback.

#![allow(non_snake_case)]

use crate::qr_decode::{
    Decoded, bounded_frame_pixels, decode_pairing_invitation, is_pairing_invitation,
};
use jni::objects::{JByteArray, JClass, JObject, JObjectArray, JString, JValue};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

pub(crate) enum Event {
    Code(String),
    Cancelled,
    Denied,
    Unavailable,
    Failed(String),
}

/// `flume` delivers from the worker thread that waits for the Activity result.
static EVENTS: Mutex<Option<flume::Sender<Event>>> = Mutex::new(None);
static SCANNING: AtomicBool = AtomicBool::new(false);

pub(crate) fn events() -> flume::Receiver<Event> {
    let (sender, receiver) = flume::unbounded();
    *EVENTS.lock().expect("QR event slot poisoned") = Some(sender);
    receiver
}

pub(crate) fn start() {
    // The Java bridge waits for the Activity result on this worker. Running it
    // on the GPUI thread would block Android's pause/resume handshake.
    if SCANNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let sender = EVENTS.lock().expect("QR event slot poisoned").clone();
    std::thread::spawn(move || {
        let event = run();
        SCANNING.store(false, Ordering::SeqCst);
        if let Some(sender) = sender {
            let _ = sender.send(event);
        }
    });
}

fn run() -> Event {
    match scan_activity() {
        Ok(Some((0, Some(code)))) if is_pairing_invitation(&code) => Event::Code(code),
        Ok(Some((0, _))) => Event::Failed(
            "That code is for something else. Scan the pairing QR from OX Desktop or ox host pair."
                .into(),
        ),
        Ok(Some((1, _))) => Event::Cancelled,
        Ok(Some((2, _))) => Event::Denied,
        Ok(Some((3, _))) => Event::Unavailable,
        Ok(Some((_, Some(message)))) if !message.is_empty() => Event::Failed(message),
        Ok(Some(_)) | Ok(None) => Event::Failed(
            "The pairing camera cannot open right now. Paste the invitation link instead.".into(),
        ),
        Err(_) => Event::Failed(
            "The pairing camera cannot open right now. Paste the invitation link instead.".into(),
        ),
    }
}

/// Call `OXQrScanner.start(Activity)` and return its `{code, payload}` pair.
fn scan_activity() -> Result<Option<(i32, Option<String>)>, String> {
    gpui_mobile::android::jni::with_env(|env| {
        let activity = gpui_mobile::android::jni::activity(env)?;
        let class = gpui_mobile::android::jni::find_app_class(env, "dev.ox.mobile.OXQrScanner")?;
        let value = env
            .call_static_method(
                &class,
                jni::jni_str!("start"),
                jni::jni_sig!("(Landroid/app/Activity;)[Ljava/lang/String;"),
                &[JValue::Object(&activity)],
            )
            .and_then(|value| value.l())
            .map_err(|error| {
                env.exception_clear();
                error.to_string()
            })?;
        if value.is_null() {
            return Ok(None);
        }
        let array = unsafe { JObjectArray::<JObject>::from_raw(env, value.as_raw()) };
        let len = array.len(env).map_err(|error| error.to_string())?;
        let code = if len > 0 {
            let item = array
                .get_element(env, 0)
                .map_err(|error| error.to_string())?;
            gpui_mobile::android::jni::get_string(env, &item)
                .parse()
                .unwrap_or(-1)
        } else {
            -1
        };
        let payload = if len > 1 {
            let item = array
                .get_element(env, 1)
                .map_err(|error| error.to_string())?;
            (!item.is_null()).then(|| gpui_mobile::android::jni::get_string(env, &item))
        } else {
            None
        };
        Ok(Some((code, payload)))
    })
}

/// Decode one luminance frame from `OXQrScannerActivity`.
///
/// Returns `null` when the frame has no QR code, an empty string when the frame
/// holds a QR code that is not an OX pairing invitation, and the invitation text
/// otherwise. The empty-string case keeps the Activity's status message useful
/// without ever handing non-pairing payloads back to the app.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_ox_mobile_OXQrScannerActivity_nativeScanFrame<'local>(
    mut env: jni::EnvUnowned<'local>,
    _class: JClass<'local>,
    luminance: JByteArray<'local>,
    width: jni::sys::jint,
    height: jni::sys::jint,
) -> JString<'local> {
    env.with_env(|env| -> jni::errors::Result<JString<'local>> {
        if width <= 0 || height <= 0 {
            return Ok(JString::default());
        }
        let width = width as usize;
        let height = height as usize;
        let Some(expected) = bounded_frame_pixels(width, height) else {
            return Ok(JString::default());
        };
        // Check the caller's dimensions and the array length before asking JNI
        // to copy the frame into Rust.
        if luminance.len(env)? != expected {
            return Ok(JString::default());
        }
        let luminance = env.convert_byte_array(luminance)?;
        match decode_pairing_invitation(&luminance, width, height) {
            Decoded::Pairing(text) => env.new_string(text),
            Decoded::NotPairing => env.new_string(""),
            Decoded::NoCode => Ok(JString::default()),
        }
    })
    .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}
