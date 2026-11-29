//! Phone-local display preferences.
//!
//! These belong to this phone and never travel to the host. The browser client
//! keeps the same choice in `localStorage` (`ox-phone-appearance`); the native
//! client stores only the text size it can apply today.

/// The app's own text size. The browser offers 12–24 px; the native setting
/// keeps the existing 16 px default and two larger stops so the control stays
/// a short, thumb-sized row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TextSize {
    #[default]
    Default,
    Larger,
    Largest,
}

impl TextSize {
    pub(crate) const ALL: [Self; 3] = [Self::Default, Self::Larger, Self::Largest];

    /// Where this choice sits in the browser's 12–24 px range.
    pub(crate) const fn base_font_px(self) -> f32 {
        match self {
            Self::Default => 16.,
            Self::Larger => 20.,
            Self::Largest => 24.,
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Larger => "Larger",
            Self::Largest => "Largest",
        }
    }

    /// A label a screen reader can read without seeing the row heading.
    pub(crate) const fn accessibility_label(self) -> &'static str {
        match self {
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

pub(crate) fn save_text_size(size: TextSize) {
    // A missing preference store only means the next launch starts at the
    // default; it must not interrupt the user's current session.
    let _ = store::save(size);
}

#[cfg(target_os = "ios")]
mod store {
    use super::TextSize;
    use std::{
        ffi::{CString, c_char},
        io,
    };

    const KEY: &str = "OXPhoneTextSize";

    unsafe extern "C" {
        fn ox_ios_preference_read(key: *const c_char, value: *mut c_char, capacity: usize)
        -> usize;
        fn ox_ios_preference_write(key: *const c_char, value: *const c_char);
    }

    pub(super) fn load() -> io::Result<String> {
        let key = CString::new(KEY).map_err(io::Error::other)?;
        let mut value = [0 as c_char; 32];
        let length =
            unsafe { ox_ios_preference_read(key.as_ptr(), value.as_mut_ptr(), value.len()) };
        if length == 0 {
            return Ok(String::new());
        }
        let bytes = value[..length].iter().map(|byte| *byte as u8).collect();
        String::from_utf8(bytes).map_err(io::Error::other)
    }

    pub(super) fn save(size: TextSize) -> io::Result<()> {
        let key = CString::new(KEY).map_err(io::Error::other)?;
        let value = CString::new(size.key()).map_err(io::Error::other)?;
        unsafe { ox_ios_preference_write(key.as_ptr(), value.as_ptr()) };
        Ok(())
    }
}

#[cfg(target_os = "android")]
pub(crate) fn initialize_android_storage(directory: Option<std::path::PathBuf>) {
    store::initialize(directory);
}

#[cfg(target_os = "android")]
mod store {
    use super::TextSize;
    use std::{fs, io, path::PathBuf, sync::OnceLock};

    const FILE: &str = "phone-preferences.json";
    static DIRECTORY: OnceLock<PathBuf> = OnceLock::new();

    pub(super) fn initialize(directory: Option<PathBuf>) {
        if let Some(directory) = directory {
            let _ = DIRECTORY.set(directory);
        }
    }

    fn path() -> io::Result<PathBuf> {
        DIRECTORY
            .get()
            .map(|directory| directory.join(FILE))
            .ok_or_else(|| io::Error::other("Android app-private storage is unavailable."))
    }

    pub(super) fn load() -> io::Result<String> {
        match fs::read_to_string(path()?) {
            Ok(text) => serde_json::from_str::<String>(&text).map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            Err(error) => Err(error),
        }
    }

    pub(super) fn save(size: TextSize) -> io::Result<()> {
        ox_desk_core::state_file::write_json(&path()?, &size.key())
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
}

#[cfg(test)]
mod tests {
    use super::TextSize;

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
    fn live_labels_name_the_setting() {
        for size in TextSize::ALL {
            assert!(size.accessibility_label().contains(size.label()));
        }
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[test]
    fn the_host_build_has_a_private_no_op_store() {
        super::save_text_size(TextSize::Largest);
        assert_eq!(super::load_text_size(), TextSize::Default);
    }
}
