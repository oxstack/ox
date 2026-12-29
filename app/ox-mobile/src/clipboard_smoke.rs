//! CI launch that copies and pastes through GPUI and the system clipboard.
//!
//! `check-ios-launch.sh` and `check-android-relaunch.sh` wait for the marker.

use gpui::{App, ClipboardItem};
use std::time::Duration;

#[cfg(target_os = "ios")]
pub(crate) fn requested() -> bool {
    std::env::args_os().any(|arg| arg == "--clipboard-test")
}

#[cfg(target_os = "android")]
pub(crate) fn requested() -> bool {
    crate::terminal_grid_smoke::launch_flag("ox-clipboard-test")
}

fn report(message: &str) {
    #[cfg(target_os = "ios")]
    eprintln!("OX Mobile {message}");
    #[cfg(target_os = "android")]
    log::info!("OX Mobile {message}");
}

pub(crate) fn run(cx: &App) {
    let executor = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        // Android refuses clipboard reads until the app's window has focus.
        for _ in 0..100 {
            cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string("ready".into())));
            if cx.update(|cx| system_text(cx)).as_deref() == Some("ready") {
                break;
            }
            executor.timer(Duration::from_millis(200)).await;
        }
        cx.update(|cx| check(cx));
    })
    .detach();
}

fn check(cx: &App) {
    // A string that fills its allocation has no spare zero byte after it, and
    // short strings land in the smallest allocator buckets.
    let mut texts: Vec<String> = [1, 15, 16, 17, 32, 4096]
        .into_iter()
        .map(|length| "x".repeat(length))
        .collect();
    texts.push("git commit --amend \"straight\" 👩‍💻 界\n".into());
    for text in texts {
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        let system = system_text(cx);
        if system.as_deref() != Some(text.as_str()) {
            report(&format!(
                "clipboard check failed: copied {} bytes, the system has {:?}",
                text.len(),
                system.map(|text| text.len())
            ));
            return;
        }
    }
    #[cfg(target_os = "android")]
    if !oversized_text_stays_in_ox(cx) {
        report("clipboard check failed: oversized text did not stay in OX");
        return;
    }
    // The large text above is still OX's own copy on Android.
    cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
    let left = [
        system_text(cx),
        cx.read_from_clipboard().and_then(|item| item.text()),
    ];
    if left.iter().flatten().any(|text| !text.is_empty()) {
        report("clipboard check failed: copying nothing did not clear the clipboard");
        return;
    }
    report("clipboard round trip matched");
}

#[cfg(target_os = "ios")]
fn system_text(cx: &App) -> Option<String> {
    cx.read_from_clipboard().and_then(|item| item.text())
}

/// The system clipboard itself, not what GPUI would paste.
#[cfg(target_os = "android")]
fn system_text(_: &App) -> Option<String> {
    gpui_mobile::packages::clipboard::get_text().ok().flatten()
}

#[cfg(target_os = "android")]
fn oversized_text_stays_in_ox(cx: &App) -> bool {
    let pasted = || cx.read_from_clipboard().and_then(|item| item.text());
    let large = "x".repeat(crate::turn_review::ANDROID_FILE_COPY_BYTES + 1);
    cx.write_to_clipboard(ClipboardItem::new_string(large.clone()));
    if pasted().as_deref() != Some(large.as_str()) {
        return false;
    }
    // Clip timestamps count milliseconds.
    std::thread::sleep(Duration::from_millis(5));
    // Another app's copy goes to the system clipboard without passing GPUI.
    if gpui_mobile::packages::clipboard::set_text("newer").is_err()
        || pasted().as_deref() != Some("newer")
    {
        return false;
    }
    cx.write_to_clipboard(ClipboardItem::new_string(large.clone()));
    pasted().as_deref() == Some(large.as_str())
}
