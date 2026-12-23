//! The software-keyboard inset of the Android window.
//!
//! An app that targets API 35 or newer is laid out edge-to-edge: the window no
//! longer shrinks for the software keyboard, and the pinned GPUI host fills
//! `WindowInsets::safe_area` from the system bars only. `OxKeyboardInset` adds a
//! zero-sized view to the window and reports `WindowInsets.Type.ime()` from
//! there, so the composer stays above the keyboard without an idle timer.

use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

use jni::objects::JValue;
use jni::{jni_sig, jni_str};

// Both Android package variants use the same IME proxy. Read the focus owner
// when Android creates the connection so an Activity recreation gets it too.
static TERMINAL_FOCUS: Mutex<Option<gpui::FocusHandle>> = Mutex::new(None);

pub(crate) fn set_terminal_focus(focus: &gpui::FocusHandle) {
    *TERMINAL_FOCUS.lock().expect("terminal focus lock") = Some(focus.clone());
}

pub(crate) fn clear_terminal_focus(focus: &gpui::FocusHandle) {
    let mut current = TERMINAL_FOCUS.lock().expect("terminal focus lock");
    if current.as_ref() == Some(focus) {
        *current = None;
    }
}

/// Called by the Android IME proxy on the UI thread.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_mobile_GpuiInputActivity_oxTerminalFocused(
    _env: *mut jni::sys::JNIEnv,
    _class: jni::sys::jclass,
) -> jni::sys::jboolean {
    jni::sys::jboolean::from(
        TERMINAL_FOCUS
            .lock()
            .expect("terminal focus lock")
            .is_some(),
    )
}

// The compose line above the keyboard, which wants correction. It gets no
// automatic capitals: the input proxy forgets each committed word, so the
// keyboard would take every word for the start of a sentence.
static PROSE_FOCUSED: AtomicBool = AtomicBool::new(false);

pub(crate) fn set_prose_focus(focused: bool) {
    PROSE_FOCUSED.store(focused, Ordering::Relaxed);
}

/// Called by the Android IME proxy on the UI thread.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_mobile_GpuiInputActivity_oxProseFocused(
    _env: *mut jni::sys::JNIEnv,
    _class: jni::sys::jclass,
) -> jni::sys::jboolean {
    jni::sys::jboolean::from(PROSE_FOCUSED.load(Ordering::Relaxed))
}

struct TerminalPinch {
    owner: gpui::FocusHandle,
    deltas: flume::Sender<f32>,
    region: [f32; 4],
}

static PINCH: Mutex<Option<TerminalPinch>> = Mutex::new(None);

pub(crate) fn watch_terminal_pinch(owner: gpui::FocusHandle) -> flume::Receiver<f32> {
    let (deltas, receiver) = flume::bounded(32);
    *PINCH.lock().unwrap() = Some(TerminalPinch {
        owner,
        deltas,
        region: [0.; 4],
    });
    receiver
}

pub(crate) fn set_terminal_pinch_area(
    owner: &gpui::FocusHandle,
    bounds: gpui::Bounds<gpui::Pixels>,
    scale: f32,
) {
    if let Some(pinch) = PINCH.lock().unwrap().as_mut().filter(|p| &p.owner == owner) {
        pinch.region = [
            f32::from(bounds.origin.x) * scale,
            f32::from(bounds.origin.y) * scale,
            f32::from(bounds.origin.x + bounds.size.width) * scale,
            f32::from(bounds.origin.y + bounds.size.height) * scale,
        ];
    }
}

pub(crate) fn clear_terminal_pinch(owner: &gpui::FocusHandle) {
    let mut pinch = PINCH.lock().unwrap();
    if pinch
        .as_ref()
        .is_some_and(|current| &current.owner == owner)
    {
        *pinch = None;
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_mobile_GpuiInputActivity_oxTerminalPinch(
    _env: *mut jni::sys::JNIEnv,
    _class: jni::sys::jclass,
    x: f32,
    y: f32,
    delta: f32,
) -> jni::sys::jboolean {
    let pinch = PINCH.lock().unwrap();
    let handled = pinch.as_ref().is_some_and(|pinch| {
        let [left, top, right, bottom] = pinch.region;
        if delta == 0. && !(x >= left && x < right && y >= top && y < bottom) {
            return false;
        }
        if delta.is_finite() {
            let _ = pinch.deltas.try_send(delta);
        }
        true
    });
    jni::sys::jboolean::from(handled)
}

struct Insets {
    bottom: i32,
    listener: Option<flume::Sender<i32>>,
}

static INSETS: Mutex<Insets> = Mutex::new(Insets {
    bottom: 0,
    listener: None,
});

pub(crate) fn visible() -> bool {
    bottom_px() > 0
}

/// The keyboard inset in physical pixels, including the navigation bar it covers.
pub(crate) fn bottom_px() -> i32 {
    INSETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .bottom
}

/// Subscribe and read the current height together, including after recreation.
pub(crate) fn watch() -> (i32, flume::Receiver<i32>) {
    let (sender, receiver) = flume::unbounded();
    let mut insets = INSETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    insets.listener = Some(sender);
    (insets.bottom, receiver)
}

/// Attach `dev.ox.mobile.OxKeyboardInset` to the running activity.
pub(crate) fn install() {
    use gpui_mobile::android::jni::{activity, find_app_class, with_env};

    let result = with_env(|env| {
        let class = find_app_class(env, "dev.ox.mobile.OxKeyboardInset")?;
        let activity = activity(env)?;
        env.call_static_method(
            &class,
            jni_str!("install"),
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
        log::warn!("keyboard inset listener unavailable: {error}");
    }
}

/// `OxKeyboardInset.nativeBottom`: called on the UI thread when the keyboard
/// inset changes.
///
/// # Safety
///
/// Called by the JVM with the declaring class and an `int`, as the Java class
/// declares it.
#[unsafe(no_mangle)]
unsafe extern "system" fn Java_dev_ox_mobile_OxKeyboardInset_nativeBottom(
    _env: *mut jni::sys::JNIEnv,
    _class: jni::sys::jclass,
    bottom: jni::sys::jint,
) {
    let mut insets = INSETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if insets.bottom != bottom {
        insets.bottom = bottom;
        if let Some(listener) = &insets.listener {
            let _ = listener.send(bottom);
        }
    }
}
