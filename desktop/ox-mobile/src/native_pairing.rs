//! Android pairing form used by the opt-in accessibility prototype.

use gpui_mobile::android::jni as bridge;
use jni::objects::{JObject, JObjectArray, JValue};

const CLASS: &str = "dev.ox.mobile.NativePairing";

pub(crate) fn prompt() -> Option<(String, String)> {
    bridge::with_env(|env| {
        let activity = bridge::activity(env)?;
        let class = bridge::find_app_class(env, CLASS)?;
        let result = env
            .call_static_method(
                &class,
                jni::jni_str!("prompt"),
                jni::jni_sig!("(Landroid/app/Activity;)[Ljava/lang/String;"),
                &[JValue::Object(&activity)],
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
