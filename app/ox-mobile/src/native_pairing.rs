//! Android pairing form and first-run entry for touch exploration.

use gpui_mobile::android::jni as bridge;
use jni::objects::{JObject, JObjectArray, JValue};
use std::sync::{
    LazyLock,
    atomic::{AtomicI64, Ordering},
};

const CLASS: &str = "dev.ox.mobile.NativePairing";

static OPEN: LazyLock<(flume::Sender<i64>, flume::Receiver<i64>)> =
    LazyLock::new(|| flume::bounded(1));
static NEXT_ENTRY: AtomicI64 = AtomicI64::new(1);

pub(crate) fn openings() -> flume::Receiver<i64> {
    OPEN.1.clone()
}

pub(crate) fn next_entry() -> i64 {
    NEXT_ENTRY.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn set_entry(ticket: i64) {
    let _ = bridge::with_env(|env| {
        let activity = bridge::activity(env)?;
        let class = bridge::find_app_class(env, CLASS)?;
        env.call_static_method(
            &class,
            jni::jni_str!("setEntry"),
            jni::jni_sig!("(Landroid/app/Activity;J)V"),
            &[JValue::Object(&activity), JValue::Long(ticket)],
        )
        .map_err(|error| {
            let _ = env.exception_clear();
            error.to_string()
        })?;
        Ok(())
    });
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_ox_mobile_NativePairing_nativeOpenEntry(
    _env: *mut jni::sys::JNIEnv,
    _class: jni::sys::jclass,
    ticket: i64,
) {
    let _ = OPEN.0.try_send(ticket);
}

pub(crate) fn prompt(ticket: i64) -> Option<(String, String)> {
    bridge::with_env(|env| {
        let activity = bridge::activity(env)?;
        let class = bridge::find_app_class(env, CLASS)?;
        let result = env
            .call_static_method(
                &class,
                jni::jni_str!("prompt"),
                jni::jni_sig!("(Landroid/app/Activity;J)[Ljava/lang/String;"),
                &[JValue::Object(&activity), JValue::Long(ticket)],
            )
            .and_then(|value| value.l())
            .map_err(|error| {
                let _ = env.exception_clear();
                error.to_string()
            })?;
        if result.is_null() {
            return Ok(None);
        }
        let fields = unsafe { JObjectArray::<JObject>::from_raw(env, result.as_raw()) };
        let address = fields
            .get_element(env, 0)
            .map_err(|error| error.to_string())?;
        let code = fields
            .get_element(env, 1)
            .map_err(|error| error.to_string())?;
        Ok(Some((
            bridge::get_string(env, &address),
            bridge::get_string(env, &code),
        )))
    })
    .ok()
    .flatten()
}

pub(crate) fn show_error(message: &str) {
    let _ = bridge::with_env(|env| {
        let activity = bridge::activity(env)?;
        let class = bridge::find_app_class(env, CLASS)?;
        let message = env.new_string(message).map_err(|error| error.to_string())?;
        env.call_static_method(
            &class,
            jni::jni_str!("showError"),
            jni::jni_sig!("(Landroid/app/Activity;Ljava/lang/String;)V"),
            &[JValue::Object(&activity), JValue::Object(message.as_ref())],
        )
        .map_err(|error| {
            let _ = env.exception_clear();
            error.to_string()
        })?;
        Ok(())
    });
}

/// The package's version code.
pub(crate) fn app_build() -> Option<String> {
    bridge::with_env(|env| {
        let activity = bridge::activity(env)?;
        let class = bridge::find_app_class(env, CLASS)?;
        let build = env
            .call_static_method(
                &class,
                jni::jni_str!("appBuild"),
                jni::jni_sig!("(Landroid/app/Activity;)Ljava/lang/String;"),
                &[JValue::Object(&activity)],
            )
            .and_then(|value| value.l())
            .map_err(|error| {
                let _ = env.exception_clear();
                error.to_string()
            })?;
        Ok(bridge::get_string(env, &build))
    })
    .ok()
}

pub(crate) fn device_identity() -> Option<(String, String)> {
    bridge::with_env(|env| {
        let activity = bridge::activity(env)?;
        let class = bridge::find_app_class(env, CLASS)?;
        let result = env
            .call_static_method(
                &class,
                jni::jni_str!("deviceIdentity"),
                jni::jni_sig!("(Landroid/app/Activity;)[Ljava/lang/String;"),
                &[JValue::Object(&activity)],
            )
            .and_then(|value| value.l())
            .map_err(|error| {
                let _ = env.exception_clear();
                error.to_string()
            })?;
        let fields = unsafe { JObjectArray::<JObject>::from_raw(env, result.as_raw()) };
        let name = fields
            .get_element(env, 0)
            .map_err(|error| error.to_string())?;
        let version = fields
            .get_element(env, 1)
            .map_err(|error| error.to_string())?;
        Ok((
            bridge::get_string(env, &name),
            bridge::get_string(env, &version),
        ))
    })
    .ok()
}
