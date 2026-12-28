//! OX's layer over the pinned gpui-mobile platform.
//!
//! On Android gpui-mobile does not open links, and after a copy the system
//! refused it pastes the older text the system still holds. On iOS it hands
//! UIKit strings without a terminating NUL. Every GPUI field, text selection
//! and terminal reaches both through [`Platform`], so they are replaced here,
//! never written twice, and everything else is passed on.
//!
//! A [`Platform`] method with a default body that gpui-mobile starts to
//! implement must be added to the delegation below.

use futures_channel::oneshot;
use gpui::{
    Action, ActivityGuard, AnyWindowHandle, BackgroundExecutor, ClipboardEntry, ClipboardItem,
    CursorStyle, ForegroundExecutor, Keymap, Menu, MenuItem, PathPromptOptions, Platform,
    PlatformDisplay, PlatformGestures, PlatformInfo, PlatformKeyboardLayout,
    PlatformKeyboardMapper, PlatformTextSystem, PlatformWindow, Result, Task, ThermalState,
    WindowAppearance, WindowParams,
};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

pub(crate) struct MobilePlatform {
    inner: Rc<dyn Platform>,
}

#[cfg(target_os = "android")]
thread_local! {
    /// A copy Android refused. GPUI and the message box, which asks for a
    /// copied image before text, both run on the main thread.
    static REFUSED: std::cell::RefCell<crate::clipboard_fallback::Fallback> = Default::default();
}

/// The newest copy, when Android refused it and still holds an older clip.
#[cfg(target_os = "android")]
pub(crate) fn refused_copy() -> Option<String> {
    REFUSED.with_borrow_mut(|refused| refused.latest(clip_stamp))
}

impl MobilePlatform {
    pub(crate) fn wrap(inner: Rc<dyn Platform>) -> Rc<dyn Platform> {
        Rc::new(Self { inner })
    }
}

/// The text an item copies. GPUI reports an empty string as no text, but a
/// terminal program copies one to clear the clipboard.
fn copied_text(item: &ClipboardItem) -> Option<String> {
    item.text().or_else(|| {
        let entries = item.entries();
        let cleared = !entries.is_empty()
            && entries
                .iter()
                .all(|entry| matches!(entry, ClipboardEntry::String(_)));
        cleared.then(String::new)
    })
}

/// Puts text on the system clipboard. Empty text clears it, which a terminal
/// program may ask for.
#[cfg(target_os = "ios")]
fn write_text(text: &str) -> bool {
    unsafe extern "C" {
        fn ox_ios_clear_clipboard();
    }
    if text.is_empty() {
        unsafe { ox_ios_clear_clipboard() };
        return true;
    }
    crate::turn_review::write_clipboard(text)
}

#[cfg(target_os = "android")]
fn write_text(text: &str) -> bool {
    if text.is_empty() {
        return gpui_mobile::packages::clipboard::set_text("").is_ok();
    }
    crate::turn_review::write_clipboard(text)
}

/// Opens a link with the app the system chose for it.
#[cfg(target_os = "ios")]
fn open_link(url: &str) -> bool {
    unsafe extern "C" {
        fn ox_ios_open_url(url: *const u8, length: usize) -> bool;
    }
    // The bridge copies exactly this slice before returning.
    unsafe { ox_ios_open_url(url.as_ptr(), url.len()) }
}

#[cfg(target_os = "android")]
fn open_link(url: &str) -> bool {
    gpui_mobile::packages::url_launcher::launch_url(url).unwrap_or(false)
}

/// Android's own timestamp of the current clip. It is part of the clip's
/// description, so reading it shows no "pasted from your clipboard" message.
#[cfg(target_os = "android")]
fn clip_stamp() -> i64 {
    use gpui_mobile::android::jni::{activity, find_app_class, with_env};
    use jni::{jni_sig, jni_str, objects::JValue};

    with_env(|env| {
        let activity = activity(env)?;
        let class = find_app_class(env, "dev.ox.mobile.OxClipboard")?;
        env.call_static_method(
            &class,
            jni_str!("stamp"),
            jni_sig!("(Landroid/app/Activity;)J"),
            &[JValue::Object(&activity)],
        )
        .and_then(|value| value.j())
        .map_err(|error| {
            env.exception_clear();
            error.to_string()
        })
    })
    .unwrap_or_default()
}

impl Platform for MobilePlatform {
    #[cfg(target_os = "ios")]
    fn write_to_clipboard(&self, item: ClipboardItem) {
        if let Some(text) = copied_text(&item) {
            write_text(&text);
        }
    }

    #[cfg(target_os = "android")]
    fn write_to_clipboard(&self, item: ClipboardItem) {
        let Some(text) = copied_text(&item) else {
            return;
        };
        if write_text(&text) {
            REFUSED.with_borrow_mut(|refused| refused.clear());
        } else {
            let stamp = clip_stamp();
            REFUSED.with_borrow_mut(|refused| refused.keep(text, stamp));
        }
    }

    #[cfg(target_os = "ios")]
    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        self.inner.read_from_clipboard()
    }

    #[cfg(target_os = "android")]
    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        refused_copy()
            .or_else(|| gpui_mobile::packages::clipboard::get_text().ok().flatten())
            .map(ClipboardItem::new_string)
    }

    fn open_url(&self, url: &str) {
        // The link itself may carry a sign-in code, so it stays out of the log.
        if !open_link(url) {
            #[cfg(target_os = "android")]
            log::warn!("no app opened the link");
            #[cfg(target_os = "ios")]
            eprintln!("OX Mobile could not open the link");
        }
    }

    fn platform_info(&self) -> PlatformInfo {
        self.inner.platform_info()
    }
    fn background_executor(&self) -> BackgroundExecutor {
        self.inner.background_executor()
    }
    fn foreground_executor(&self) -> ForegroundExecutor {
        self.inner.foreground_executor()
    }
    fn text_system(&self) -> Arc<dyn PlatformTextSystem> {
        self.inner.text_system()
    }
    fn run(&self, on_finish_launching: Box<dyn 'static + FnOnce()>) {
        self.inner.run(on_finish_launching)
    }
    fn quit(&self) {
        self.inner.quit()
    }
    fn restart(&self, binary_path: Option<PathBuf>, arguments: Vec<OsString>) {
        self.inner.restart(binary_path, arguments)
    }
    fn activate(&self, ignoring_other_apps: bool) {
        self.inner.activate(ignoring_other_apps)
    }
    fn hide(&self) {
        self.inner.hide()
    }
    fn hide_other_apps(&self) {
        self.inner.hide_other_apps()
    }
    fn unhide_other_apps(&self) {
        self.inner.unhide_other_apps()
    }
    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        self.inner.displays()
    }
    fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        self.inner.primary_display()
    }
    fn on_displays_changed(&self, callback: Box<dyn FnMut()>) {
        self.inner.on_displays_changed(callback)
    }
    fn active_window(&self) -> Option<AnyWindowHandle> {
        self.inner.active_window()
    }
    fn open_window(
        &self,
        handle: AnyWindowHandle,
        options: WindowParams,
    ) -> Result<Box<dyn PlatformWindow>> {
        self.inner.open_window(handle, options)
    }
    fn window_appearance(&self) -> WindowAppearance {
        self.inner.window_appearance()
    }
    fn on_open_urls(&self, callback: Box<dyn FnMut(Vec<String>)>) {
        self.inner.on_open_urls(callback)
    }
    fn register_url_scheme(&self, url: &str) -> Task<Result<()>> {
        self.inner.register_url_scheme(url)
    }
    fn prompt_for_paths(
        &self,
        options: PathPromptOptions,
    ) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
        self.inner.prompt_for_paths(options)
    }
    fn prompt_for_new_path(
        &self,
        directory: &Path,
        suggested_name: Option<&str>,
    ) -> oneshot::Receiver<Result<Option<PathBuf>>> {
        self.inner.prompt_for_new_path(directory, suggested_name)
    }
    fn can_select_mixed_files_and_dirs(&self) -> bool {
        self.inner.can_select_mixed_files_and_dirs()
    }
    fn reveal_path(&self, path: &Path) {
        self.inner.reveal_path(path)
    }
    fn open_with_system(&self, path: &Path) {
        self.inner.open_with_system(path)
    }
    fn on_quit(&self, callback: Box<dyn FnMut() -> bool>) {
        self.inner.on_quit(callback)
    }
    fn on_reopen(&self, callback: Box<dyn FnMut()>) {
        self.inner.on_reopen(callback)
    }
    fn on_system_sleep(&self, callback: Box<dyn FnMut()>) {
        self.inner.on_system_sleep(callback)
    }
    fn on_system_wake(&self, callback: Box<dyn FnMut()>) {
        self.inner.on_system_wake(callback)
    }
    fn gestures(&self) -> Option<Rc<dyn PlatformGestures>> {
        self.inner.gestures()
    }
    fn set_menus(&self, menus: Vec<Menu>, keymap: &Keymap) {
        self.inner.set_menus(menus, keymap)
    }
    fn set_dock_menu(&self, menu: Vec<MenuItem>, keymap: &Keymap) {
        self.inner.set_dock_menu(menu, keymap)
    }
    fn on_app_menu_action(&self, callback: Box<dyn FnMut(&dyn Action)>) {
        self.inner.on_app_menu_action(callback)
    }
    fn on_will_open_app_menu(&self, callback: Box<dyn FnMut()>) {
        self.inner.on_will_open_app_menu(callback)
    }
    fn on_validate_app_menu_command(&self, callback: Box<dyn FnMut(&dyn Action) -> bool>) {
        self.inner.on_validate_app_menu_command(callback)
    }
    fn thermal_state(&self) -> ThermalState {
        self.inner.thermal_state()
    }
    fn on_thermal_state_change(&self, callback: Box<dyn FnMut()>) {
        self.inner.on_thermal_state_change(callback)
    }
    fn prevent_idle_sleep(&self, reason: &str) -> Task<Result<ActivityGuard>> {
        self.inner.prevent_idle_sleep(reason)
    }
    fn app_path(&self) -> Result<PathBuf> {
        self.inner.app_path()
    }
    fn path_for_auxiliary_executable(&self, name: &str) -> Result<PathBuf> {
        self.inner.path_for_auxiliary_executable(name)
    }
    fn set_cursor_style(&self, style: CursorStyle) {
        self.inner.set_cursor_style(style)
    }
    fn hide_cursor_until_mouse_moves(&self) {
        self.inner.hide_cursor_until_mouse_moves()
    }
    fn is_cursor_visible(&self) -> bool {
        self.inner.is_cursor_visible()
    }
    fn should_auto_hide_scrollbars(&self) -> bool {
        self.inner.should_auto_hide_scrollbars()
    }
    fn write_credentials(&self, url: &str, username: &str, password: &[u8]) -> Task<Result<()>> {
        self.inner.write_credentials(url, username, password)
    }
    fn read_credentials(&self, url: &str) -> Task<Result<Option<(String, Vec<u8>)>>> {
        self.inner.read_credentials(url)
    }
    fn delete_credentials(&self, url: &str) -> Task<Result<()>> {
        self.inner.delete_credentials(url)
    }
    fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
        self.inner.keyboard_layout()
    }
    fn keyboard_mapper(&self) -> Rc<dyn PlatformKeyboardMapper> {
        self.inner.keyboard_mapper()
    }
    fn on_keyboard_layout_change(&self, callback: Box<dyn FnMut()>) {
        self.inner.on_keyboard_layout_change(callback)
    }
}
