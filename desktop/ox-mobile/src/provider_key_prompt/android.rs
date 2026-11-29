//! Native, secure provider-key entry for Android.
//!
//! The GPUI text field goes through the ordinary Android input method. On a
//! real device that can offer personalized learning, suggestions and autofill
//! for a masked field, sending an API key to the keyboard's dictionary or to an
//! autofill provider. This module asks `dev.ox.mobile.ProviderKeyPrompt` for an
//! `AlertDialog` with a native password `EditText` instead. The application
//! receives the value only once, when the operator submits it.
//!
//! The Activity reports back through
//! [`Java_dev_ox_mobile_ProviderKeyPrompt_nativeFinish`], which calls
//! `super::finish` exactly once per prompt. Cancelling, back, an outside tap
//! and Activity teardown all report `None` after clearing the field.

#![cfg(target_os = "android")]

use std::io;

use jni::objects::{JClass, JString, JValue};

const CLASS: &str = "dev.ox.mobile.ProviderKeyPrompt";

/// Show the secure prompt for `ticket`.
///
/// Returns `Err` only when the call that schedules the dialog cannot be made:
/// no attached Activity, no app class, or a failed JNI call. Once the call is
/// scheduled, a failure to present the native dialog reports cancellation
/// through [`super::finish`] instead of returning here, so the caller must
/// wait for the result either way.
pub(super) fn present(ticket: u64, title: &str, detail: &str) -> io::Result<()> {
    let ticket = java_ticket(ticket)?;
    gpui_mobile::android::jni::with_env(|env| {
        let activity = gpui_mobile::android::jni::activity(env)?;
        let class = gpui_mobile::android::jni::find_app_class(env, CLASS)?;
        let title = env.new_string(title).map_err(|error| {
            env.exception_clear();
            error.to_string()
        })?;
        let detail = env.new_string(detail).map_err(|error| {
            env.exception_clear();
            error.to_string()
        })?;
        env.call_static_method(
            &class,
            jni::jni_str!("present"),
            jni::jni_sig!("(Landroid/app/Activity;JLjava/lang/String;Ljava/lang/String;)V"),
            &[
                JValue::Object(&activity),
                JValue::Long(ticket),
                JValue::Object(&title),
                JValue::Object(&detail),
            ],
        )
        .map_err(|error| {
            env.exception_clear();
            error.to_string()
        })?;
        Ok(())
    })
    .map_err(io::Error::other)
}

/// Close the prompt for `ticket` if it is still open, without reporting a
/// result. This is the caller's programmatic close; only the named ticket is
/// affected.
pub(super) fn dismiss(ticket: u64) {
    let Ok(ticket) = java_ticket(ticket) else {
        return;
    };
    let _ = gpui_mobile::android::jni::with_env(|env| {
        let class = gpui_mobile::android::jni::find_app_class(env, CLASS)?;
        env.call_static_method(
            &class,
            jni::jni_str!("dismiss"),
            jni::jni_sig!("(J)V"),
            &[JValue::Long(ticket)],
        )
        .map_err(|error| {
            env.exception_clear();
            error.to_string()
        })?;
        Ok(())
    });
}

fn java_ticket(ticket: u64) -> io::Result<jni::sys::jlong> {
    if ticket == 0 || ticket > jni::sys::jlong::MAX as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "provider key prompt ticket must be positive",
        ));
    }
    Ok(ticket as jni::sys::jlong)
}

/// Called by `ProviderKeyPrompt` on the Android UI thread when a dialog closes:
/// the submitted key, or null after a cancel.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_ox_mobile_ProviderKeyPrompt_nativeFinish<'local>(
    mut env: jni::EnvUnowned<'local>,
    _class: JClass<'local>,
    ticket: jni::sys::jlong,
    value: JString<'local>,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        if ticket > 0 {
            let value = if value.is_null() {
                None
            } else {
                Some(gpui_mobile::android::jni::get_string(env, &value))
            };
            super::finish(ticket as u64, value);
        }
        Ok(())
    })
    .resolve::<jni::errors::ThrowRuntimeExAndDefault>();
}
