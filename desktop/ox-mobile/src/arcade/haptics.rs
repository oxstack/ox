//! Cross-platform tactile feedback and native iOS edge-swipe navigation events.
//!
//! Haptics honor the platform's own accessibility and system haptic settings.

/// Semantic tactile feedback levels matching the C/JNI ABI (`0..=4`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum Haptic {
    Light = 0,
    Medium = 1,
    Success = 2,
    Warning = 3,
    Error = 4,
}

#[cfg(target_os = "ios")]
unsafe extern "C" {
    fn ox_ios_haptic(kind: u8);
}

/// Fire a native haptic pulse on iOS or Android. No-op on desktop host tests.
#[allow(dead_code)]
pub(crate) fn trigger(kind: Haptic) {
    #[cfg(target_os = "ios")]
    {
        // SAFETY: `ox_ios_haptic` is a C ABI function defined in `App.m` that
        // accepts any `uint8_t` discriminant and dispatches to UIKit on the
        // main thread.
        unsafe { ox_ios_haptic(kind as u8) };
    }
    #[cfg(target_os = "android")]
    {
        use gpui_mobile::android::jni::{activity, find_app_class, with_env};
        use jni::{jni_sig, jni_str, objects::JValue};

        let _ = with_env(|env| {
            let class = find_app_class(env, "dev.ox.mobile.OxHaptics")?;
            let act = activity(env)?;
            env.call_static_method(
                &class,
                jni_str!("trigger"),
                jni_sig!("(Landroid/app/Activity;I)V"),
                &[JValue::Object(&act), JValue::Int(i32::from(kind as u8))],
            )
            .map_err(|error| {
                env.exception_clear();
                error.to_string()
            })?;
            Ok(())
        });
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        let _ = kind;
    }
}

#[cfg(target_os = "ios")]
pub(crate) mod ios_edge_back {
    use std::sync::Mutex;

    static LISTENER: Mutex<Option<flume::Sender<()>>> = Mutex::new(None);

    /// Subscribe to left-edge swipe-back gestures recognized by UIKit.
    pub(crate) fn watch() -> flume::Receiver<()> {
        let (sender, receiver) = flume::unbounded();
        *LISTENER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sender);
        receiver
    }

    /// UIKit calls this on the main thread when a left-edge back swipe completes.
    #[unsafe(no_mangle)]
    extern "C" fn ox_mobile_edge_back() {
        let listener = LISTENER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(sender) = listener.as_ref() {
            let _ = sender.send(());
        }
    }
}

/// Choose a semantic haptic pulse for an approval decision label.
#[allow(dead_code)]
pub(crate) fn approval_haptic(label: &str) -> Haptic {
    let lower = label.to_ascii_lowercase();
    if lower.contains("deny")
        || lower.contains("decline")
        || lower.contains("cancel")
        || lower.contains("reject")
        || lower.contains("block")
    {
        Haptic::Warning
    } else {
        Haptic::Success
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn haptic_discriminants_match_platform_abi() {
        assert_eq!(Haptic::Light as u8, 0);
        assert_eq!(Haptic::Medium as u8, 1);
        assert_eq!(Haptic::Success as u8, 2);
        assert_eq!(Haptic::Warning as u8, 3);
        assert_eq!(Haptic::Error as u8, 4);
    }

    #[test]
    fn approval_haptic_distinguishes_allow_and_deny() {
        assert_eq!(approval_haptic("Allow once"), Haptic::Success);
        assert_eq!(approval_haptic("Allow for session"), Haptic::Success);
        assert_eq!(approval_haptic("Approve"), Haptic::Success);
        assert_eq!(approval_haptic("Deny"), Haptic::Warning);
        assert_eq!(approval_haptic("Decline"), Haptic::Warning);
        assert_eq!(approval_haptic("Cancel"), Haptic::Warning);
    }

    #[test]
    fn trigger_is_a_safe_noop_on_host() {
        trigger(Haptic::Light);
        trigger(Haptic::Medium);
        trigger(Haptic::Success);
        trigger(Haptic::Warning);
        trigger(Haptic::Error);
    }
}
