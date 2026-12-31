//! Display and input preferences stored on this phone.

/// The app's text size choice, with two explicit sizes and a default that
/// follows the Android system preference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TextSize {
    #[default]
    Default,
    Larger,
    Largest,
}

impl TextSize {
    pub(crate) const ALL: [Self; 3] = [Self::Default, Self::Larger, Self::Largest];

    /// The fixed sizes, including the fallback when Android metrics are unavailable.
    pub(crate) const fn base_font_px(self) -> f32 {
        match self {
            Self::Default => 16.,
            Self::Larger => 20.,
            Self::Largest => 24.,
        }
    }

    #[cfg(any(target_os = "android", test))]
    pub(crate) fn android_font_px(self, system: Option<f32>) -> f32 {
        if self == Self::Default {
            system
                .filter(|size| size.is_finite() && *size > 0.)
                .unwrap_or(self.base_font_px())
        } else {
            self.base_font_px()
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Default if cfg!(target_os = "android") => "System",
            Self::Default => "Default",
            Self::Larger => "Larger",
            Self::Largest => "Largest",
        }
    }

    /// A label a screen reader can read without seeing the row heading.
    pub(crate) const fn accessibility_label(self) -> &'static str {
        match self {
            Self::Default if cfg!(target_os = "android") => "System text size",
            Self::Default => "Default text size",
            Self::Larger => "Larger text size",
            Self::Largest => "Largest text size",
        }
    }

    /// The value written to phone-private storage.
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Larger => "larger",
            Self::Largest => "largest",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "default" => Some(Self::Default),
            "larger" => Some(Self::Larger),
            "largest" => Some(Self::Largest),
            _ => None,
        }
    }
}

pub(crate) fn load_text_size() -> TextSize {
    store::load()
        .ok()
        .and_then(|value| TextSize::parse(&value))
        .unwrap_or_default()
}

pub(crate) fn save_text_size(size: TextSize) -> std::io::Result<()> {
    store::save(size)
}

/// Light, dark, or whatever this phone is set to. The browser stores the same
/// three values as `theme` in `ox-phone-appearance`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    pub(crate) const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }

    /// A label a screen reader can read without seeing the row heading.
    pub(crate) const fn accessibility_label(self) -> &'static str {
        match self {
            Self::System => "System appearance",
            Self::Light => "Light appearance",
            Self::Dark => "Dark appearance",
        }
    }

    /// The value written to phone-private storage.
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "system" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }

    /// Whether the app should paint dark for this choice on a phone that
    /// currently reports `platform_is_dark`.
    pub(crate) const fn resolves_dark(self, platform_is_dark: bool) -> bool {
        match self {
            Self::System => platform_is_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }

    /// UIKit's `UIUserInterfaceStyle`: 0 follows the system, 1 is light and
    /// 2 is dark. The native composer and the app window take this value so
    /// their system colours agree with the GPUI theme.
    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    pub(crate) const fn ios_style_code(self) -> i32 {
        match self {
            Self::System => 0,
            Self::Light => 1,
            Self::Dark => 2,
        }
    }
}

pub(crate) fn load_appearance() -> Appearance {
    store::load_appearance()
        .ok()
        .and_then(|value| Appearance::parse(&value))
        .unwrap_or_default()
}

pub(crate) fn save_appearance(appearance: Appearance) -> std::io::Result<()> {
    store::save_appearance(appearance)
}

/// Whether the app asks for reduced motion in addition to the phone's own
/// accessibility setting. The app can only reduce motion: a phone that asks
/// for it always wins, so the default follows the phone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ReduceMotion {
    #[default]
    System,
    Reduced,
}

impl ReduceMotion {
    /// The value written to phone-private storage.
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Reduced => "reduced",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "system" => Some(Self::System),
            "reduced" => Some(Self::Reduced),
            _ => None,
        }
    }

    /// Whether the app has explicitly asked to reduce motion.
    pub(crate) const fn reduces(self) -> bool {
        matches!(self, Self::Reduced)
    }

    /// Whether to animate. The system value can be unavailable on Android.
    pub(crate) const fn motion_allowed(self, system_motion_allowed: Option<bool>) -> Option<bool> {
        if self.reduces() {
            Some(false)
        } else {
            system_motion_allowed
        }
    }
}

pub(crate) fn load_reduce_motion() -> ReduceMotion {
    store::load_reduce_motion()
        .ok()
        .and_then(|value| ReduceMotion::parse(&value))
        .unwrap_or_default()
}

pub(crate) fn save_reduce_motion(reduce_motion: ReduceMotion) -> std::io::Result<()> {
    store::save_reduce_motion(reduce_motion)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum EnterKey {
    #[default]
    NewLine,
    Send,
}

impl EnterKey {
    pub(crate) const ALL: [Self; 2] = [Self::NewLine, Self::Send];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::NewLine => "Insert a new line",
            Self::Send => "Send the message",
        }
    }

    const fn key(self) -> &'static str {
        match self {
            Self::NewLine => "newline",
            Self::Send => "send",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "newline" => Some(Self::NewLine),
            "send" => Some(Self::Send),
            _ => None,
        }
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn allow_shared_checkout_rewind() -> bool {
    store::shared_restore().is_ok_and(|s| s == "allow")
}
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn save_shared_restore(on: bool) -> std::io::Result<()> {
    store::save_shared_restore(if on { "allow" } else { "ask" })
}
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn queue_next() -> bool {
    store::queue_next().is_ok_and(|s| s == "queue")
}
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn save_queue_next(queue: bool) -> std::io::Result<()> {
    store::save_queue(if queue { "queue" } else { "steer" })
}
pub(crate) fn load_enter_key() -> EnterKey {
    store::load_enter_key()
        .ok()
        .and_then(|value| EnterKey::parse(&value))
        .unwrap_or_default()
}

pub(crate) fn save_enter_key(key: EnterKey) -> std::io::Result<()> {
    store::save_enter_key(key)
}

/// Whether removing a paired host asks for a second confirmation tap before
/// clearing this phone's pairing credentials and drafts for that host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ConfirmHostRemoval {
    #[default]
    Confirm,
    Immediate,
}

impl ConfirmHostRemoval {
    pub(crate) const fn confirms(self) -> bool {
        matches!(self, Self::Confirm)
    }

    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Confirm => "confirm",
            Self::Immediate => "immediate",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "confirm" => Some(Self::Confirm),
            "immediate" => Some(Self::Immediate),
            _ => None,
        }
    }
}

/// Whether removing a worktree that holds uncommitted or ignored files asks for a
/// second tap. The files are gone either way; this is the setting that turns the
/// question off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ConfirmWorktreeRemoval {
    #[default]
    Confirm,
    Immediate,
}

impl ConfirmWorktreeRemoval {
    pub(crate) const fn confirms(self) -> bool {
        matches!(self, Self::Confirm)
    }

    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Confirm => "confirm",
            Self::Immediate => "immediate",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "confirm" => Some(Self::Confirm),
            "immediate" => Some(Self::Immediate),
            _ => None,
        }
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn load_confirm_worktree_removal() -> ConfirmWorktreeRemoval {
    store::load_confirm_worktree_removal()
        .ok()
        .and_then(|value| ConfirmWorktreeRemoval::parse(&value))
        .unwrap_or_default()
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn save_confirm_worktree_removal(choice: ConfirmWorktreeRemoval) -> std::io::Result<()> {
    store::save_confirm_worktree_removal(choice)
}

#[allow(dead_code)]
pub(crate) fn load_confirm_host_removal() -> ConfirmHostRemoval {
    store::load_confirm_host_removal()
        .ok()
        .and_then(|value| ConfirmHostRemoval::parse(&value))
        .unwrap_or_default()
}

#[allow(dead_code)]
pub(crate) fn save_confirm_host_removal(choice: ConfirmHostRemoval) -> std::io::Result<()> {
    store::save_confirm_host_removal(choice)
}

#[allow(dead_code)]
pub(crate) fn load_arcade_best_scores() -> ox_desk_core::pocket_arcade::BestScores {
    store::load_arcade_best_scores()
        .ok()
        .map(|value| ox_desk_core::pocket_arcade::BestScores::parse(&value))
        .unwrap_or_default()
}

#[allow(dead_code)]
pub(crate) fn save_arcade_best_scores(
    scores: ox_desk_core::pocket_arcade::BestScores,
) -> std::io::Result<()> {
    store::save_arcade_best_scores(&scores.encode())
}

/// The All hosts scope on Home and its options. A missing or damaged value
/// reads as the defaults.
pub(crate) fn load_all_hosts() -> crate::all_hosts::Preferences {
    crate::all_hosts::Preferences::parse(&store::load_all_hosts().unwrap_or_default())
}

pub(crate) fn save_all_hosts(preferences: &crate::all_hosts::Preferences) -> std::io::Result<()> {
    store::save_all_hosts(&preferences.encode())
}

/// Whether this kind of terminal opens with the compose line.
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn terminal_composes(kind: crate::terminal_touch::Kind) -> bool {
    crate::terminal_touch::composes(&store::load_terminal_input(kind).unwrap_or_default())
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn save_terminal_composes(
    kind: crate::terminal_touch::Kind,
    compose: bool,
) -> std::io::Result<()> {
    store::save_terminal_input(kind, crate::terminal_touch::Kind::choice(compose))
}

/// Whether agent terminals offer fixes for misspelled words.
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn terminal_spelling() -> bool {
    crate::terminal_spelling::suggests(&store::load_terminal_spelling().unwrap_or_default())
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn save_terminal_spelling(suggest: bool) -> std::io::Result<()> {
    store::save_terminal_spelling(crate::terminal_spelling::choice(suggest))
}

/// Words the user asked not to fix, on this phone only.
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn terminal_ignored_words() -> Vec<String> {
    crate::terminal_spelling::parse_ignored(
        &store::load_terminal_ignored_words().unwrap_or_default(),
    )
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn save_terminal_ignored_words(words: &str) -> std::io::Result<()> {
    store::save_terminal_ignored_words(words)
}

/// Zoom steps from the text size, as the last terminal was left.
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn terminal_zoom() -> i8 {
    store::load_terminal_zoom()
        .ok()
        .and_then(|zoom| zoom.trim().parse().ok())
        .unwrap_or_default()
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn save_terminal_zoom(zoom: i8) -> std::io::Result<()> {
    store::save_terminal_zoom(&zoom.to_string())
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn confirm_multiline_terminal_paste() -> bool {
    store::load_confirm_multiline_terminal_paste().unwrap_or(false)
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn save_confirm_multiline_terminal_paste(enabled: bool) -> std::io::Result<()> {
    store::save_confirm_multiline_terminal_paste(enabled)
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn terminal_font() -> Option<String> {
    store::load_terminal_font()
        .ok()
        .filter(|font| !font.is_empty())
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn save_terminal_font(font: &str) -> std::io::Result<()> {
    store::save_terminal_font(font)
}

#[cfg(target_os = "ios")]
mod store {
    use super::{
        Appearance, ConfirmHostRemoval, ConfirmWorktreeRemoval, EnterKey, ReduceMotion, TextSize,
    };
    use std::{
        ffi::{CString, c_char},
        io,
    };

    const TEXT_SIZE_KEY: &str = "OXPhoneTextSize";
    const CONFIRM_WORKTREE_REMOVAL_KEY: &str = "OXPhoneConfirmWorktreeRemoval";
    const APPEARANCE_KEY: &str = "OXPhoneAppearance";
    const REDUCE_MOTION_KEY: &str = "OXPhoneReduceMotion";
    const ENTER_KEY: &str = "OXPhoneEnterKey";
    const CONFIRM_HOST_REMOVAL_KEY: &str = "OXPhoneConfirmHostRemoval";
    const ARCADE_BEST_KEY: &str = "OXPhoneArcadeBest";
    const ALL_HOSTS_KEY: &str = "OXPhoneAllHosts";
    /// Room for the excluded pairings of many hosts.
    const ALL_HOSTS_CAPACITY: usize = 16 << 10;

    unsafe extern "C" {
        fn ox_ios_preference_read(key: *const c_char, value: *mut c_char, capacity: usize)
        -> usize;
        fn ox_ios_preference_write(key: *const c_char, value: *const c_char);
    }

    fn read(key: &'static str) -> io::Result<String> {
        read_with_capacity(key, 256)
    }

    /// `ox_ios_preference_read` reads nothing when the value does not fit.
    fn read_with_capacity(key: &'static str, capacity: usize) -> io::Result<String> {
        let key = CString::new(key).map_err(io::Error::other)?;
        let mut value: Vec<c_char> = vec![0; capacity];
        let length =
            unsafe { ox_ios_preference_read(key.as_ptr(), value.as_mut_ptr(), value.len()) };
        if length == 0 {
            return Ok(String::new());
        }
        let bytes = value[..length].iter().map(|byte| *byte as u8).collect();
        String::from_utf8(bytes).map_err(io::Error::other)
    }

    fn write(key: &'static str, value: &str) -> io::Result<()> {
        let key = CString::new(key).map_err(io::Error::other)?;
        let value = CString::new(value).map_err(io::Error::other)?;
        unsafe { ox_ios_preference_write(key.as_ptr(), value.as_ptr()) };
        Ok(())
    }

    pub(super) fn load() -> io::Result<String> {
        read(TEXT_SIZE_KEY)
    }

    pub(super) fn save(size: TextSize) -> io::Result<()> {
        write(TEXT_SIZE_KEY, size.key())
    }

    pub(super) fn load_appearance() -> io::Result<String> {
        read(APPEARANCE_KEY)
    }

    pub(super) fn save_appearance(appearance: Appearance) -> io::Result<()> {
        write(APPEARANCE_KEY, appearance.key())
    }

    pub(super) fn load_reduce_motion() -> io::Result<String> {
        read(REDUCE_MOTION_KEY)
    }

    pub(super) fn save_reduce_motion(reduce_motion: ReduceMotion) -> io::Result<()> {
        write(REDUCE_MOTION_KEY, reduce_motion.key())
    }

    pub(super) fn shared_restore() -> io::Result<String> {
        read("OXAllowSharedCheckoutRewind")
    }
    pub(super) fn save_shared_restore(value: &str) -> io::Result<()> {
        write("OXAllowSharedCheckoutRewind", value)
    }
    pub(super) fn queue_next() -> io::Result<String> {
        read("OXPhoneQueueNext")
    }
    pub(super) fn save_queue(value: &str) -> io::Result<()> {
        write("OXPhoneQueueNext", value)
    }
    pub(super) fn load_enter_key() -> io::Result<String> {
        read(ENTER_KEY)
    }

    pub(super) fn save_enter_key(key: EnterKey) -> io::Result<()> {
        write(ENTER_KEY, key.key())
    }

    pub(super) fn load_terminal_font() -> io::Result<String> {
        read("OXPhoneTerminalFont")
    }

    pub(super) fn save_terminal_font(font: &str) -> io::Result<()> {
        write("OXPhoneTerminalFont", font)
    }

    pub(super) fn load_terminal_input(kind: crate::terminal_touch::Kind) -> io::Result<String> {
        read(terminal_input_key(kind))
    }

    pub(super) fn save_terminal_input(
        kind: crate::terminal_touch::Kind,
        choice: &str,
    ) -> io::Result<()> {
        write(terminal_input_key(kind), choice)
    }

    fn terminal_input_key(kind: crate::terminal_touch::Kind) -> &'static str {
        match kind {
            crate::terminal_touch::Kind::Agent => "OXPhoneTerminalInputAgent",
            crate::terminal_touch::Kind::Shell => "OXPhoneTerminalInputShell",
        }
    }

    pub(super) fn load_terminal_spelling() -> io::Result<String> {
        read("OXPhoneTerminalSpelling")
    }

    pub(super) fn save_terminal_spelling(choice: &str) -> io::Result<()> {
        write("OXPhoneTerminalSpelling", choice)
    }

    pub(super) fn load_terminal_ignored_words() -> io::Result<String> {
        read_with_capacity(
            "OXPhoneTerminalIgnoredWords",
            crate::terminal_spelling::IGNORED_CAPACITY,
        )
    }

    pub(super) fn save_terminal_ignored_words(words: &str) -> io::Result<()> {
        write("OXPhoneTerminalIgnoredWords", words)
    }

    pub(super) fn load_terminal_zoom() -> io::Result<String> {
        read("OXPhoneTerminalZoom")
    }

    pub(super) fn save_terminal_zoom(zoom: &str) -> io::Result<()> {
        write("OXPhoneTerminalZoom", zoom)
    }

    pub(super) fn load_confirm_multiline_terminal_paste() -> io::Result<bool> {
        Ok(read("OXPhoneConfirmMultilineTerminalPaste")? == "true")
    }

    pub(super) fn save_confirm_multiline_terminal_paste(enabled: bool) -> io::Result<()> {
        write(
            "OXPhoneConfirmMultilineTerminalPaste",
            if enabled { "true" } else { "false" },
        )
    }

    pub(super) fn load_confirm_worktree_removal() -> io::Result<String> {
        read(CONFIRM_WORKTREE_REMOVAL_KEY)
    }

    pub(super) fn save_confirm_worktree_removal(choice: ConfirmWorktreeRemoval) -> io::Result<()> {
        write(CONFIRM_WORKTREE_REMOVAL_KEY, choice.key())
    }

    pub(super) fn load_confirm_host_removal() -> io::Result<String> {
        read(CONFIRM_HOST_REMOVAL_KEY)
    }

    pub(super) fn save_confirm_host_removal(choice: ConfirmHostRemoval) -> io::Result<()> {
        write(CONFIRM_HOST_REMOVAL_KEY, choice.key())
    }

    pub(super) fn load_arcade_best_scores() -> io::Result<String> {
        read(ARCADE_BEST_KEY)
    }

    pub(super) fn save_arcade_best_scores(encoded: &str) -> io::Result<()> {
        write(ARCADE_BEST_KEY, encoded)
    }

    pub(super) fn load_all_hosts() -> io::Result<String> {
        read_with_capacity(ALL_HOSTS_KEY, ALL_HOSTS_CAPACITY)
    }

    pub(super) fn save_all_hosts(encoded: &str) -> io::Result<()> {
        write(ALL_HOSTS_KEY, encoded)
    }
}

#[cfg(target_os = "android")]
pub(crate) fn initialize_android_storage(directory: Option<std::path::PathBuf>) {
    store::initialize(directory);
}

#[cfg(target_os = "android")]
mod store {
    use super::{
        Appearance, ConfirmHostRemoval, ConfirmWorktreeRemoval, EnterKey, ReduceMotion, TextSize,
    };
    use std::{
        collections::HashMap,
        fs, io,
        path::PathBuf,
        sync::{Mutex, OnceLock},
    };

    /// The text size keeps the file name and JSON string it has always used,
    /// so a stored setting survives the arrival of the appearance choice.
    const TEXT_SIZE_FILE: &str = "phone-preferences.json";
    const APPEARANCE_FILE: &str = "phone-appearance.json";
    const REDUCE_MOTION_FILE: &str = "phone-reduce-motion.json";
    const ENTER_KEY_FILE: &str = "phone-enter-key.json";
    const CONFIRM_HOST_REMOVAL_FILE: &str = "phone-confirm-host-removal.json";
    const CONFIRM_WORKTREE_REMOVAL_FILE: &str = "phone-confirm-worktree-removal.json";
    const ARCADE_BEST_FILE: &str = "phone-arcade-best.json";
    const ALL_HOSTS_FILE: &str = "phone-all-hosts.json";
    static DIRECTORY: OnceLock<PathBuf> = OnceLock::new();
    static CACHE: OnceLock<Mutex<HashMap<&'static str, String>>> = OnceLock::new();

    fn cache() -> &'static Mutex<HashMap<&'static str, String>> {
        CACHE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub(super) fn initialize(directory: Option<PathBuf>) {
        if let Some(directory) = directory {
            let _ = DIRECTORY.set(directory);
        }
    }

    fn path(file: &str) -> io::Result<PathBuf> {
        DIRECTORY
            .get()
            .map(|directory| directory.join(file))
            .ok_or_else(|| io::Error::other("Android app-private storage is unavailable."))
    }

    fn read(file: &'static str) -> io::Result<String> {
        if let Ok(guard) = cache().lock()
            && let Some(cached) = guard.get(file)
        {
            return Ok(cached.clone());
        }
        let loaded = match fs::read_to_string(path(file)?) {
            Ok(text) => serde_json::from_str::<String>(&text).map_err(io::Error::other)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error),
        };
        if let Ok(mut guard) = cache().lock() {
            guard.insert(file, loaded.clone());
        }
        Ok(loaded)
    }

    fn write_cached(file: &'static str, value: &str) -> io::Result<()> {
        ox_desk_core::state_file::write_json(&path(file)?, &value)?;
        if let Ok(mut guard) = cache().lock() {
            guard.insert(file, value.to_owned());
        }
        Ok(())
    }

    pub(super) fn load() -> io::Result<String> {
        read(TEXT_SIZE_FILE)
    }

    pub(super) fn save(size: TextSize) -> io::Result<()> {
        write_cached(TEXT_SIZE_FILE, size.key())
    }

    pub(super) fn load_appearance() -> io::Result<String> {
        read(APPEARANCE_FILE)
    }

    pub(super) fn save_appearance(appearance: Appearance) -> io::Result<()> {
        write_cached(APPEARANCE_FILE, appearance.key())
    }

    pub(super) fn load_reduce_motion() -> io::Result<String> {
        read(REDUCE_MOTION_FILE)
    }

    pub(super) fn save_reduce_motion(reduce_motion: ReduceMotion) -> io::Result<()> {
        write_cached(REDUCE_MOTION_FILE, reduce_motion.key())
    }

    pub(super) fn shared_restore() -> io::Result<String> {
        read("allow_shared_checkout_rewind.json")
    }
    pub(super) fn save_shared_restore(value: &str) -> io::Result<()> {
        write_cached("allow_shared_checkout_rewind.json", value)
    }
    pub(super) fn queue_next() -> io::Result<String> {
        read("phone-queue-next.json")
    }
    pub(super) fn save_queue(value: &str) -> io::Result<()> {
        write_cached("phone-queue-next.json", value)
    }
    pub(super) fn load_enter_key() -> io::Result<String> {
        read(ENTER_KEY_FILE)
    }

    pub(super) fn save_enter_key(key: EnterKey) -> io::Result<()> {
        write_cached(ENTER_KEY_FILE, key.key())
    }

    pub(super) fn load_terminal_font() -> io::Result<String> {
        read("phone-terminal-font.json")
    }

    pub(super) fn save_terminal_font(font: &str) -> io::Result<()> {
        write_cached("phone-terminal-font.json", font)
    }

    pub(super) fn load_terminal_input(kind: crate::terminal_touch::Kind) -> io::Result<String> {
        read(terminal_input_key(kind))
    }

    pub(super) fn save_terminal_input(
        kind: crate::terminal_touch::Kind,
        choice: &str,
    ) -> io::Result<()> {
        write_cached(terminal_input_key(kind), choice)
    }

    fn terminal_input_key(kind: crate::terminal_touch::Kind) -> &'static str {
        match kind {
            crate::terminal_touch::Kind::Agent => "phone-terminal-input-agent.json",
            crate::terminal_touch::Kind::Shell => "phone-terminal-input-shell.json",
        }
    }

    pub(super) fn load_terminal_spelling() -> io::Result<String> {
        read("phone-terminal-spelling.json")
    }

    pub(super) fn save_terminal_spelling(choice: &str) -> io::Result<()> {
        write_cached("phone-terminal-spelling.json", choice)
    }

    pub(super) fn load_terminal_ignored_words() -> io::Result<String> {
        read("phone-terminal-ignored-words.json")
    }

    pub(super) fn save_terminal_ignored_words(words: &str) -> io::Result<()> {
        write_cached("phone-terminal-ignored-words.json", words)
    }

    pub(super) fn load_terminal_zoom() -> io::Result<String> {
        read("phone-terminal-zoom.json")
    }

    pub(super) fn save_terminal_zoom(zoom: &str) -> io::Result<()> {
        write_cached("phone-terminal-zoom.json", zoom)
    }

    pub(super) fn load_confirm_multiline_terminal_paste() -> io::Result<bool> {
        Ok(read("phone-confirm-terminal-paste.json")? == "true")
    }

    pub(super) fn save_confirm_multiline_terminal_paste(enabled: bool) -> io::Result<()> {
        write_cached(
            "phone-confirm-terminal-paste.json",
            if enabled { "true" } else { "false" },
        )
    }

    pub(super) fn load_confirm_worktree_removal() -> io::Result<String> {
        read(CONFIRM_WORKTREE_REMOVAL_FILE)
    }

    pub(super) fn save_confirm_worktree_removal(choice: ConfirmWorktreeRemoval) -> io::Result<()> {
        write_cached(CONFIRM_WORKTREE_REMOVAL_FILE, choice.key())
    }

    pub(super) fn load_confirm_host_removal() -> io::Result<String> {
        read(CONFIRM_HOST_REMOVAL_FILE)
    }

    pub(super) fn save_confirm_host_removal(choice: ConfirmHostRemoval) -> io::Result<()> {
        write_cached(CONFIRM_HOST_REMOVAL_FILE, choice.key())
    }

    pub(super) fn load_arcade_best_scores() -> io::Result<String> {
        read(ARCADE_BEST_FILE)
    }

    pub(super) fn save_arcade_best_scores(encoded: &str) -> io::Result<()> {
        write_cached(ARCADE_BEST_FILE, encoded)
    }

    pub(super) fn load_all_hosts() -> io::Result<String> {
        read(ALL_HOSTS_FILE)
    }

    pub(super) fn save_all_hosts(encoded: &str) -> io::Result<()> {
        write_cached(ALL_HOSTS_FILE, encoded)
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod store {
    use std::io;

    // The preference belongs to a phone. Host tests only exercise the type and
    // its parsing, so there is nothing to read or write here.
    pub(super) fn load() -> io::Result<String> {
        Ok(String::new())
    }

    pub(super) fn save(_: super::TextSize) -> io::Result<()> {
        Ok(())
    }

    pub(super) fn load_appearance() -> io::Result<String> {
        Ok(String::new())
    }

    pub(super) fn save_appearance(_: super::Appearance) -> io::Result<()> {
        Ok(())
    }

    pub(super) fn load_reduce_motion() -> io::Result<String> {
        Ok(String::new())
    }

    pub(super) fn save_reduce_motion(_: super::ReduceMotion) -> io::Result<()> {
        Ok(())
    }

    pub(super) fn load_enter_key() -> io::Result<String> {
        Ok(String::new())
    }

    pub(super) fn save_enter_key(_: super::EnterKey) -> io::Result<()> {
        Ok(())
    }

    pub(super) fn load_confirm_host_removal() -> io::Result<String> {
        Ok(String::new())
    }

    pub(super) fn save_confirm_host_removal(_: super::ConfirmHostRemoval) -> io::Result<()> {
        Ok(())
    }

    pub(super) fn load_arcade_best_scores() -> io::Result<String> {
        Ok(String::new())
    }

    pub(super) fn save_arcade_best_scores(_: &str) -> io::Result<()> {
        Ok(())
    }

    pub(super) fn load_all_hosts() -> io::Result<String> {
        Ok(String::new())
    }

    pub(super) fn save_all_hosts(_: &str) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Appearance, ConfirmHostRemoval, ConfirmWorktreeRemoval, EnterKey, ReduceMotion, TextSize,
    };

    #[test]
    fn worktree_removal_confirmation_defaults_to_confirm() {
        assert!(ConfirmWorktreeRemoval::default().confirms());
        assert_eq!(
            ConfirmWorktreeRemoval::parse(ConfirmWorktreeRemoval::Immediate.key()),
            Some(ConfirmWorktreeRemoval::Immediate)
        );
        assert!(!ConfirmWorktreeRemoval::Immediate.confirms());
        assert_eq!(ConfirmWorktreeRemoval::parse("nonsense"), None);
    }

    #[test]
    fn host_removal_confirmation_defaults_to_confirm_and_round_trips() {
        assert!(ConfirmHostRemoval::default().confirms());
        assert_eq!(
            ConfirmHostRemoval::parse(ConfirmHostRemoval::Confirm.key()),
            Some(ConfirmHostRemoval::Confirm)
        );
        assert_eq!(
            ConfirmHostRemoval::parse(ConfirmHostRemoval::Immediate.key()),
            Some(ConfirmHostRemoval::Immediate)
        );
        assert_eq!(
            ConfirmHostRemoval::parse(" immediate \n"),
            Some(ConfirmHostRemoval::Immediate)
        );
        assert!(!ConfirmHostRemoval::Immediate.confirms());
        assert_eq!(ConfirmHostRemoval::parse("other"), None);
        assert_eq!(
            super::load_confirm_host_removal(),
            ConfirmHostRemoval::Confirm
        );
        assert!(super::save_confirm_host_removal(ConfirmHostRemoval::Immediate).is_ok());
    }

    #[test]
    fn an_unset_or_unknown_enter_key_keeps_newlines() {
        for key in EnterKey::ALL {
            assert_eq!(EnterKey::parse(key.key()), Some(key));
            assert!(!key.label().is_empty());
        }
        assert_eq!(EnterKey::parse("").unwrap_or_default(), EnterKey::NewLine);
        assert_eq!(
            EnterKey::parse("future").unwrap_or_default(),
            EnterKey::NewLine
        );
    }

    #[test]
    fn stored_values_round_trip() {
        for size in TextSize::ALL {
            assert_eq!(TextSize::parse(size.key()), Some(size));
        }
        assert_eq!(TextSize::parse(" larger \n"), Some(TextSize::Larger));
    }

    #[test]
    fn unknown_or_empty_values_fall_back_to_the_default() {
        assert_eq!(TextSize::parse(""), None);
        assert_eq!(TextSize::parse("huge"), None);
        assert_eq!(TextSize::parse("DEFAULT"), None);
    }

    #[test]
    fn sizes_grow_from_the_existing_default() {
        assert_eq!(TextSize::Default.base_font_px(), 16.);
        assert!(TextSize::Larger.base_font_px() > TextSize::Default.base_font_px());
        assert!(TextSize::Largest.base_font_px() > TextSize::Larger.base_font_px());
    }

    #[test]
    fn android_system_text_is_independent_of_explicit_overrides() {
        assert_eq!(TextSize::Default.android_font_px(Some(27.5)), 27.5);
        for unavailable in [None, Some(f32::NAN), Some(f32::INFINITY), Some(0.)] {
            assert_eq!(TextSize::Default.android_font_px(unavailable), 16.);
        }
        assert_eq!(TextSize::Larger.android_font_px(Some(27.5)), 20.);
        assert_eq!(TextSize::Largest.android_font_px(Some(27.5)), 24.);
        assert_eq!(TextSize::Default.key(), "default");
    }

    #[test]
    fn live_labels_name_the_setting() {
        for size in TextSize::ALL {
            assert!(size.accessibility_label().contains(size.label()));
        }
        for appearance in Appearance::ALL {
            assert!(
                appearance
                    .accessibility_label()
                    .contains(appearance.label())
            );
        }
    }

    #[test]
    fn appearance_values_round_trip() {
        for appearance in Appearance::ALL {
            assert_eq!(Appearance::parse(appearance.key()), Some(appearance));
        }
        assert_eq!(Appearance::parse(" light \n"), Some(Appearance::Light));
    }

    #[test]
    fn unknown_or_empty_appearance_values_follow_the_phone() {
        assert_eq!(Appearance::parse(""), None);
        assert_eq!(Appearance::parse("auto"), None);
        assert_eq!(Appearance::parse("DARK"), None);
        assert_eq!(Appearance::default(), Appearance::System);
    }

    #[test]
    fn only_the_system_choice_follows_the_phone() {
        assert!(Appearance::System.resolves_dark(true));
        assert!(!Appearance::System.resolves_dark(false));
        assert!(!Appearance::Light.resolves_dark(true));
        assert!(Appearance::Dark.resolves_dark(false));
    }

    #[test]
    fn reduce_motion_values_round_trip_and_default_to_the_system() {
        for reduce_motion in [ReduceMotion::System, ReduceMotion::Reduced] {
            assert_eq!(
                ReduceMotion::parse(reduce_motion.key()),
                Some(reduce_motion)
            );
        }
        assert_eq!(
            ReduceMotion::parse(" reduced \n"),
            Some(ReduceMotion::Reduced)
        );
        assert_eq!(ReduceMotion::parse(""), None);
        assert_eq!(ReduceMotion::parse("on"), None);
        assert_eq!(ReduceMotion::parse("REDUCED"), None);
        assert_eq!(ReduceMotion::default(), ReduceMotion::System);
    }

    #[test]
    fn the_app_can_reduce_motion_but_never_re_enable_the_phone() {
        for system in [Some(true), Some(false), None] {
            assert_eq!(ReduceMotion::System.motion_allowed(system), system);
            assert_eq!(ReduceMotion::Reduced.motion_allowed(system), Some(false));
        }
        assert!(!ReduceMotion::System.reduces());
        assert!(ReduceMotion::Reduced.reduces());
    }

    #[test]
    fn ios_styles_are_ui_user_interface_styles() {
        // UIKit: 0 is unspecified (follow the system), 1 light, 2 dark.
        assert_eq!(Appearance::System.ios_style_code(), 0);
        assert_eq!(Appearance::Light.ios_style_code(), 1);
        assert_eq!(Appearance::Dark.ios_style_code(), 2);
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[test]
    fn the_host_build_has_a_private_no_op_store() {
        super::save_text_size(TextSize::Largest).unwrap();
        assert_eq!(super::load_text_size(), TextSize::Default);
        super::save_appearance(Appearance::Dark).unwrap();
        assert_eq!(super::load_appearance(), Appearance::System);
        super::save_reduce_motion(ReduceMotion::Reduced).unwrap();
        assert_eq!(super::load_reduce_motion(), ReduceMotion::System);
        super::save_enter_key(EnterKey::Send).unwrap();
        assert_eq!(super::load_enter_key(), EnterKey::NewLine);
        let mut all_hosts = crate::all_hosts::Preferences::default();
        all_hosts.set_scope(crate::all_hosts::ScopeChoice::All);
        super::save_all_hosts(&all_hosts).unwrap();
        assert_eq!(
            super::load_all_hosts(),
            crate::all_hosts::Preferences::default()
        );
    }
}
