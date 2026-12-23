//! Android's system Back: the gesture, the navigation button and the key.
//!
//! `Mobile` publishes whether Back would do something inside the app. While it
//! would, Android 13 and newer hands Back to the callback `OxBack` registers;
//! older versions ask through `GpuiInputActivity.onBackPressed`. At the root
//! nothing is registered, so Android leaves the app its own way.

use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

use jni::objects::JValue;
use jni::{jni_sig, jni_str};

static ENABLED: AtomicBool = AtomicBool::new(false);
static LISTENER: Mutex<Option<flume::Sender<()>>> = Mutex::new(None);

/// Subscribe to system Back presses that belong to the app.
pub(crate) fn watch() -> flume::Receiver<()> {
    let (sender, receiver) = flume::unbounded();
    *LISTENER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sender);
    receiver
}

/// Say whether Back does something in the app. Only a change crosses into Java.
///
/// `render` calls this, and GPUI may run it on a heap stack segment. ART checks
/// the stack pointer against the thread's own stack and answers every call from
/// a segment with `StackOverflowError`, so the call waits until the frame is done.
pub(crate) fn set_enabled(enabled: bool, cx: &mut gpui::App) {
    if ENABLED.swap(enabled, Ordering::AcqRel) != enabled {
        cx.defer(move |_| register(enabled));
    }
}

fn register(enabled: bool) {
    use gpui_mobile::android::jni::{activity, find_app_class, with_env};

    let result = with_env(|env| {
        let class = find_app_class(env, "dev.ox.mobile.OxBack")?;
        let activity = activity(env)?;
        env.call_static_method(
            &class,
            jni_str!("setEnabled"),
            jni_sig!("(Landroid/app/Activity;Z)V"),
            &[JValue::Object(&activity), JValue::Bool(enabled)],
        )
        .map_err(|error| {
            env.exception_clear();
            error.to_string()
        })?;
        Ok(())
    });
    if let Err(error) = result {
        log::warn!("system Back callback unavailable: {error}");
    }
}

/// Whether an Escape key event can only be Android's Back. GPUI maps both to
/// `escape`. Android 13 and newer keeps Back out of the key queue, and a
/// hardware keyboard has an Escape key of its own.
pub(crate) fn escape_is_back() -> bool {
    use gpui_mobile::android::jni::{activity, find_app_class, with_env};

    with_env(|env| {
        let class = find_app_class(env, "dev.ox.mobile.OxBack")?;
        let activity = activity(env)?;
        env.call_static_method(
            &class,
            jni_str!("escapeIsBack"),
            jni_sig!("(Landroid/app/Activity;)Z"),
            &[JValue::Object(&activity)],
        )
        .and_then(|value| value.z())
        .map_err(|error| {
            env.exception_clear();
            error.to_string()
        })
    })
    .unwrap_or(false)
}

/// Take one Back press, or leave it to Android at the root.
fn deliver() -> bool {
    ENABLED.load(Ordering::Acquire)
        && LISTENER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|listener| listener.send(()).is_ok())
}

/// `OxBack.nativeBack`: the registered callback fired on the UI thread.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_ox_mobile_OxBack_nativeBack(
    _env: *mut jni::sys::JNIEnv,
    _class: jni::sys::jclass,
) {
    deliver();
}

/// `GpuiInputActivity.oxBack`: Back before Android 13, on the UI thread.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_mobile_GpuiInputActivity_oxBack(
    _env: *mut jni::sys::JNIEnv,
    _class: jni::sys::jclass,
) -> jni::sys::jboolean {
    jni::sys::jboolean::from(deliver())
}
