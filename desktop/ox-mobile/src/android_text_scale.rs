//! Android's SP conversion and live configuration notifications.
use gpui_mobile::android::jni::{activity, find_app_class, with_env};
use jni::{jni_sig, jni_str, objects::JValue};
use std::sync::Mutex;

static LISTENER: Mutex<Option<flume::Sender<()>>> = Mutex::new(None);

pub(crate) fn font_px() -> Option<f32> {
    with_env(|env| {
        let class = find_app_class(env, "dev.ox.mobile.OxTextScale")?;
        let activity = activity(env)?;
        env.call_static_method(
            &class,
            jni_str!("baseSize"),
            jni_sig!("(Landroid/app/Activity;)F"),
            &[JValue::Object(&activity)],
        )
        .and_then(|value| value.f())
        .map_err(|error| {
            env.exception_clear();
            error.to_string()
        })
    })
    .ok()
}

pub(crate) fn watch() -> flume::Receiver<()> {
    let (sender, receiver) = flume::unbounded();
    *LISTENER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sender);
    let result = with_env(|env| {
        let class = find_app_class(env, "dev.ox.mobile.OxTextScale")?;
        let activity = activity(env)?;
        env.call_static_method(
            &class,
            jni_str!("watch"),
            jni_sig!("(Landroid/app/Activity;)V"),
            &[JValue::Object(&activity)],
        )
        .map_err(|error| {
            env.exception_clear();
            error.to_string()
        })?;
        Ok(())
    });
    if let Err(error) = result {
        log::warn!("Android text-size listener unavailable: {error}");
    }
    receiver
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_ox_mobile_OxTextScale_changed(
    _env: *mut jni::sys::JNIEnv,
    _class: jni::sys::jclass,
) {
    let listener = LISTENER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(listener) = listener.as_ref() {
        let _ = listener.send(());
    }
}
