//! Android device-owner authentication.
//!
//! The system owns the prompt: API 30 and newer use
//! `android.hardware.biometrics.BiometricPrompt` with a strong biometric or
//! the device credential, and API 28 and 29 use
//! `KeyguardManager.createConfirmDeviceCredentialIntent`. The app never draws
//! or stores a PIN.
//!
//! [`authenticate`] is the one-shot integration contract for the shared
//! `device_auth` policy:
//!
//! - It returns a receiver that yields exactly one result:
//!   `0` allowed, `1` cancelled, `2` unavailable and `3` denied.
//! - It asks `dev.ox.mobile.OXDevicePrompt` to start one non-exported
//!   `OXDevicePromptActivity`. The Activity calls
//!   [`Java_dev_ox_mobile_OXDevicePrompt_nativeResult`] once after the system
//!   prompt finishes.
//! - A missing, stale or replayed callback can never allow: only the exact
//!   live request id can complete the pending receiver, and an unknown result
//!   code becomes `3` (denied).
//! - A second request while one is pending is refused immediately. Process
//!   recreation, Back and invalid request ids finish without reporting
//!   success.
//!
//! Nothing here persists an authorization. Callers repeat the system prompt
//! for every protected operation.

use jni::{jni_sig, jni_str, objects::JValue};
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};

// The caller maps 0 allowed, 1 cancelled, 2 unavailable and 3 denied. Only
// the bridge's own refusal code is needed here.
const DENIED: i32 = 3;

struct Pending {
    request: u64,
    reply: flume::Sender<i32>,
}

static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

/// Ask the Android system to authenticate the device owner once.
///
/// `reason` is one of the shared `device_auth::Reason` values: terminal,
/// change terminal protection, send selected keys, change key-transfer
/// protection. It must be called from the Android process that owns the
/// foreground Activity. The returned receiver yields one of the result codes
/// documented on this module.
pub(crate) fn authenticate(reason: i32) -> flume::Receiver<i32> {
    if !(0..=3).contains(&reason) {
        return answered(DENIED);
    }

    let request = next_request();
    let (reply, receiver) = flume::bounded(1);
    {
        let mut pending = PENDING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if pending.is_some() {
            return answered(DENIED);
        }
        *pending = Some(Pending { request, reply });
    }

    if start(request, reason).is_err() {
        // The Java bridge reports its own failures through the same callback.
        // This path covers a missing Activity, class or JNI method.
        finish(request, DENIED);
    }
    receiver
}

fn next_request() -> u64 {
    loop {
        let request = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
        // Zero is reserved for an invalid or absent request id.
        if request != 0 {
            return request;
        }
    }
}

fn answered(result: i32) -> flume::Receiver<i32> {
    let (sender, receiver) = flume::bounded(1);
    let _ = sender.try_send(result);
    receiver
}

fn start(request: u64, reason: i32) -> Result<(), ()> {
    gpui_mobile::android::jni::with_env(|env| {
        let activity = gpui_mobile::android::jni::activity(env)?;
        let class = gpui_mobile::android::jni::find_app_class(env, "dev.ox.mobile.OXDevicePrompt")?;
        env.call_static_method(
            &class,
            jni_str!("start"),
            jni_sig!("(Landroid/app/Activity;JI)V"),
            &[
                JValue::Object(&activity),
                JValue::Long(request as i64),
                JValue::Int(reason),
            ],
        )
        .map_err(|error| {
            env.exception_clear();
            error.to_string()
        })?;
        Ok(())
    })
    .map_err(|_| ())
}

fn finish(request: u64, result: i32) {
    let result = if (0..=3).contains(&result) {
        result
    } else {
        DENIED
    };
    let mut pending = PENDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if pending.as_ref().is_some_and(|item| item.request == request) {
        if let Some(Pending { reply, .. }) = pending.take() {
            let _ = reply.try_send(result);
        }
    }
}

/// `OXDevicePrompt.nativeResult`: the single terminal callback for one request.
///
/// # Safety
///
/// Called by the JVM with the declaring class, a `long` request id and an
/// `int` result, exactly as the Java class declares it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_ox_mobile_OXDevicePrompt_nativeResult(
    _env: jni::sys::JNIEnv,
    _class: jni::sys::jclass,
    request: jni::sys::jlong,
    result: jni::sys::jint,
) {
    finish(request as u64, result);
}
