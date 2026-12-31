#![cfg(any(target_os = "ios", target_os = "android", test))]

#[cfg(any(target_os = "ios", target_os = "android", test))]
mod arcade;

#[cfg(any(target_os = "ios", target_os = "android"))]
mod about;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod all_hosts;

#[cfg(any(target_os = "ios", target_os = "android", test))]
mod advanced_configuration;

#[cfg(any(target_os = "ios", target_os = "android"))]
mod provider_key_prompt;
#[cfg(any(target_os = "ios", target_os = "android"))]
mod provider_keys;

#[cfg(all(target_os = "android", feature = "android-fcm"))]
mod android_alerts;
#[cfg(target_os = "android")]
mod android_back;
#[cfg(target_os = "android")]
mod android_device_prompt;
#[cfg(all(target_os = "android", feature = "android-fcm"))]
pub mod android_fcm;
#[cfg(target_os = "android")]
mod android_qr;
// iOS uses the notification preferences. The Firebase pilot uses its own settings.
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
mod alert_settings;
mod approval_routing;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod ask_arrival;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod back;
#[cfg(any(target_os = "ios", target_os = "android"))]
mod catalog;
#[cfg(any(target_os = "android", test))]
mod clipboard_fallback;
#[cfg(any(
    all(target_os = "ios", target_abi = "sim"),
    all(target_os = "android", debug_assertions)
))]
mod clipboard_smoke;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod code_copy;
#[cfg(any(target_os = "ios", test))]
mod composer_caret;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod composer_mentions;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod conversation_options;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod conversation_view;
#[cfg(any(target_os = "ios", target_os = "android"))]
mod credentials;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod credentials_store;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod defined_projects;
#[cfg(any(target_os = "ios", target_os = "android"))]
mod device_auth;
#[cfg(any(target_os = "ios", target_os = "android"))]
mod device_identity;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod device_invitation;
#[cfg(any(target_os = "ios", target_os = "android"))]
mod devices;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod drafts;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod handoff;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod handoff_history;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod host_card;
#[cfg(any(target_os = "ios", target_os = "android"))]
mod host_connection;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod host_status;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod invitation_open;
#[cfg(target_os = "ios")]
mod ios_composer;
#[cfg(target_os = "ios")]
mod ios_qr;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod key_transfer;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod keyboard_dismiss;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod launch_cache;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod layout;
mod linked_worker_open;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod literal_text;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod live_sessions;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod markdown_cache;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod mission_control_model;
#[cfg(any(target_os = "ios", target_os = "android"))]
mod mobile;
mod move_open;
mod move_status;
#[cfg(target_os = "android")]
mod native_pairing;
#[cfg(any(target_os = "android", target_os = "ios", test))]
mod native_transcript;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod new_thread_route;
#[cfg(all(
    feature = "paired-terminal-smoke",
    any(
        all(target_os = "ios", target_abi = "sim"),
        all(target_os = "android", debug_assertions)
    )
))]
mod paired_terminal_smoke;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod pairing_expiry;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod pairing_open;
#[cfg(any(target_os = "ios", target_os = "android"))]
mod platform;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod preferences;
#[cfg(any(target_os = "ios", target_os = "android"))]
mod probe;
#[path = "../../common/protocol_update.rs"]
mod protocol_update;
#[cfg(any(target_os = "ios", target_os = "android"))]
#[path = "../../common/protocol_update_task.rs"]
mod protocol_update_task;
#[cfg(all(test, not(any(target_os = "ios", target_os = "android"))))]
#[path = "providers/catalog.rs"]
mod provider_catalog;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod provider_setup;
#[cfg(any(target_os = "ios", target_os = "android"))]
mod providers;
#[cfg(target_os = "android")]
mod qr_decode;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod read_link;
mod reconnect;
#[cfg(any(target_os = "ios", test))]
mod relay_vouch;
#[cfg(any(target_os = "ios", target_os = "android"))]
mod remote;
mod rotation;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod route_picker;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod routine_drafts;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod routine_times;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod routine_tools;
#[cfg(any(target_os = "ios", target_os = "android"))]
mod running;
#[cfg(any(target_os = "android", test))]
mod screen_insets;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod session_end;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod session_link;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod session_usage;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod settings_ui;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod standby_link;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod starred_models;
#[cfg(any(target_os = "ios", target_os = "android"))]
mod storage;
#[cfg(any(target_os = "ios", target_os = "android"))]
mod terminal;
#[cfg(any(
    all(target_os = "ios", target_abi = "sim"),
    all(target_os = "android", debug_assertions)
))]
mod terminal_grid_smoke;
#[cfg(all(
    feature = "paired-terminal-smoke",
    any(
        all(target_os = "ios", not(target_abi = "sim")),
        all(target_os = "android", not(debug_assertions))
    )
))]
compile_error!("paired-terminal-smoke is for simulator and debug builds only");
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod terminal_commit;
#[cfg(any(target_os = "ios", target_os = "android"))]
#[path = "../../common/terminal_view.rs"]
mod terminal_grid_view;
#[cfg(any(target_os = "ios", target_os = "android", test))]
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
mod terminal_spelling;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod terminal_touch;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod transcript_find;
#[cfg(any(target_os = "ios", target_os = "android"))]
mod updates;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod web_search;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod worker_launch;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod worker_links;

#[cfg(any(
    target_os = "ios",
    all(target_os = "android", feature = "android-fcm"),
    test
))]
pub(crate) mod tap;

#[cfg(any(target_os = "ios", target_os = "android", test))]
mod signin_policy;

#[cfg(target_os = "android")]
mod android_ime;
#[cfg(target_os = "android")]
mod android_text_scale;

#[cfg(any(target_os = "ios", target_os = "android"))]
mod destination_review;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod move_destinations;

#[cfg(any(target_os = "ios", target_os = "android", test))]
mod catalog_rows;

#[cfg(any(target_os = "ios", target_os = "android", test))]
mod session_tree;

#[cfg(any(target_os = "ios", target_os = "android", test))]
mod file_change;
#[cfg(any(target_os = "ios", target_os = "android", test))]
mod file_preview;
#[cfg(any(test, all(target_os = "ios", feature = "live-activity")))]
pub(crate) mod live_activity;

pub mod push;

#[cfg(any(target_os = "ios", target_os = "android", test))]
mod project_memory;

#[cfg(any(target_os = "ios", target_os = "android", test))]
mod host_behavior;
#[cfg(any(target_os = "ios", target_os = "android"))]
mod host_details;

#[cfg(any(target_os = "ios", target_os = "android"))]
use gpui::{
    App, AppContext, FocusHandle, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, WindowOptions, div,
};
#[cfg(any(target_os = "ios", target_os = "android"))]
use gpui_component::Root;

#[cfg(any(target_os = "ios", target_os = "android", test))]
mod turn_review;

#[cfg(any(target_os = "ios", target_os = "android"))]
fn keyboard_on_tap(input: impl IntoElement, focus: FocusHandle) -> impl IntoElement {
    // Dismissing the system keyboard can leave the GPUI editor focused.
    div()
        .child(input)
        .capture_any_mouse_down(move |event, window, _| {
            if event.button == MouseButton::Left && focus.is_focused(window) {
                crate::mobile::reopen_keyboard();
            }
        })
}

/// Room a protected GPUI call is guaranteed before it runs. GPUI moves `Div`
/// layout, prepaint and paint onto a heap segment when less than this remains,
/// but Taffy then lays out the whole subtree below that call without coming back
/// through a protected entry point. It needs about 1.8 KiB per level at
/// `opt-level = 1`, so 2 MiB covers about 1,100 levels. The crate's 128 KiB
/// default let the 1000-level `--stack-stress` tree overflow inside Taffy.
#[cfg(any(target_os = "ios", target_os = "android"))]
const MINIMUM_STACK: usize = 2 << 20;
/// Size of each heap segment. A protected call nested inside a segment reuses it
/// until less than [`MINIMUM_STACK`] remains, so each segment holds about 2 MiB
/// of nested `Div` frames (about 6 KiB per level). `stacker` cannot read the
/// main thread's stack limit on iOS, so there every top-level protected call
/// maps a fresh segment. Mapping costs more as segments grow: on an iPhone 4 MiB
/// segments cost about 0.3 ms of main-thread time per frame more than 2 MiB,
/// and 32 MiB segments about 0.8 ms more.
#[cfg(any(target_os = "ios", target_os = "android"))]
const STACK_SEGMENT: usize = 4 << 20;

/// The endpoint key a relay admits, kept in the app's private storage
/// (excluded from backups on iOS) across launches. On iOS the phone also
/// vouches for it at the relay gate.
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn endpoint_key() -> std::io::Result<[u8; 32]> {
    let path = storage::path("iroh-endpoint-key.json")?;
    let key = ox_host_web::iroh_link::load_or_create_key(&path)?;
    storage::protect(&path)?;
    Ok(key)
}

#[cfg(any(target_os = "ios", target_os = "android"))]
fn launch(cx: &mut App) {
    // Before the first frame, so every protected call sees these sizes.
    stacksafe::set_minimum_stack_size(MINIMUM_STACK);
    stacksafe::set_stack_allocation_size(STACK_SEGMENT);
    gpui_component::init(cx);
    #[cfg(target_os = "android")]
    arcade::install_bold_faces(cx);
    ox_host_web::iroh_link::set_key_source(endpoint_key);
    if let Ok(path) = storage::path("iroh-addresses.json") {
        ox_host_web::iroh_link::set_address_cache(path);
    }
    #[cfg(any(
        all(target_os = "ios", target_abi = "sim"),
        all(target_os = "android", debug_assertions)
    ))]
    if clipboard_smoke::requested() {
        clipboard_smoke::run(cx);
    }
    cx.open_window(WindowOptions::default(), |window, cx| {
        #[cfg(any(
            all(target_os = "ios", target_abi = "sim"),
            all(target_os = "android", debug_assertions)
        ))]
        if terminal_grid_smoke::requested() {
            let app = cx.new(|_| terminal_grid_smoke::TerminalGridSmoke::new());
            return cx.new(|cx| Root::new(app, window, cx));
        }
        #[cfg(all(
            feature = "paired-terminal-smoke",
            any(
                all(target_os = "ios", target_abi = "sim"),
                all(target_os = "android", debug_assertions)
            )
        ))]
        if let Some(mut config) = paired_terminal_smoke::requested() {
            if let Some(fixture) = config.preview.take() {
                let app = cx.new(|cx| {
                    let mut app = mobile::Mobile::new(window, cx);
                    app.start_preview_smoke(config, fixture, window, cx);
                    app
                });
                return cx.new(|cx| Root::new(app, window, cx));
            }
            let app = cx.new(|cx| paired_terminal_smoke::Smoke::new(config, window, cx));
            return cx.new(|cx| Root::new(app, window, cx));
        }
        let app = cx.new(|cx| mobile::Mobile::new(window, cx));
        cx.new(|cx| Root::new(app, window, cx))
    })
    .expect("open OX Mobile");
}

/// Makes a write to a closed socket fail with `EPIPE` instead of killing the
/// app. Rust ignores `SIGPIPE` before `main`, but OX Mobile is a library that
/// UIKit or Android starts, so that never runs here. Without this, writing to a
/// host connection the other side has closed ends the process with signal 13,
/// and iOS writes no crash report for it.
#[cfg(any(target_os = "ios", target_os = "android"))]
fn ignore_sigpipe() {
    // SAFETY: `SIG_IGN` installs no handler code, and the disposition is
    // process-wide, so setting it once at startup is enough.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
}

/// `--sigpipe-test`: write to a socket whose peer is gone. With `SIGPIPE`
/// ignored the write returns `EPIPE` and the marker prints; otherwise the
/// process dies silently.
#[cfg(all(target_os = "ios", target_abi = "sim"))]
fn sigpipe_test() {
    use std::io::Write as _;
    let (mut ours, theirs) = std::os::unix::net::UnixStream::pair().expect("socket pair");
    drop(theirs);
    let error = ours
        .write_all(b"ox")
        .expect_err("a write to a closed socket must fail");
    eprintln!("OX Mobile survived a write to a closed socket: {error}");
}

/// Starts GPUI inside the UIKit host. gpui-mobile's own `run_app` does the same
/// but builds the platform itself, which leaves no place for OX's layer, and
/// takes no asset source, which leaves every icon blank on iPhone.
#[cfg(target_os = "ios")]
#[unsafe(no_mangle)]
pub extern "C" fn ox_ios_run_app() {
    use gpui_mobile::ios::{IosPlatform, ffi};
    use std::{cell::RefCell, rc::Rc};

    thread_local! {
        // UIKit owns the run loop. Dropping this handle would release the app.
        static APPLICATION: RefCell<Option<gpui::ApplicationHandle>> = const { RefCell::new(None) };
    }

    ignore_sigpipe();
    #[cfg(all(target_os = "ios", target_abi = "sim"))]
    if std::env::args_os().any(|arg| arg == "--sigpipe-test") {
        sigpipe_test();
    }
    ffi::gpui_ios_initialize();
    let platform = platform::MobilePlatform::wrap(Rc::new(IosPlatform::new()));
    let application = gpui::Application::with_platform(platform)
        .with_assets(gpui_kit_assets::Assets)
        .run_embedded(launch);
    APPLICATION.with(|slot| slot.replace(Some(application)));
    // `run_embedded` only stored `launch`; this runs it.
    ffi::gpui_ios_did_finish_launching(std::ptr::null_mut());
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    use gpui_mobile::android::jni;
    ignore_sigpipe();
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("ox-mobile"),
    );
    jni::install_panic_hook();
    credentials::android::initialize(app.internal_data_path());
    #[cfg(feature = "android-fcm")]
    android_alerts::initialize(app.internal_data_path());
    preferences::initialize_android_storage(app.internal_data_path());
    jni::init_platform(&app);
    #[cfg(feature = "android-fcm")]
    android_fcm::capture_launch_intent();
    let platform = jni::shared_platform().expect("Android GPUI platform");
    gpui::Application::with_platform(platform::MobilePlatform::wrap(platform.into_rc()))
        .with_assets(gpui_kit_assets::Assets)
        .run(launch);
    // The Android GPUI platform and its native activity are process-scoped.
    // Once its event loop has shut down, let Android start a new process for
    // the next activity, including an activity recreated after a locale change.
    log::info!("OX Mobile Android activity loop ended; releasing the process");
    // SAFETY: we own this process and the native event loop has unwound. Skip
    // C exit handlers while platform-wide renderer and worker threads remain.
    unsafe { libc::_exit(0) };
}

#[cfg(any(target_os = "ios", target_os = "android", test))]
mod image_attachments;
