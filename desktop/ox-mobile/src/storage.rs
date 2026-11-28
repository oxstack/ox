//! App-private local storage on the phone. The Android directory is the
//! activity's UID-private `filesDir`; iOS uses Application Support with data
//! protection and backup exclusion applied by `DraftStorage.m`.

use std::{io, path::PathBuf};

#[cfg(target_os = "android")]
static DIRECTORY: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

#[cfg(target_os = "android")]
pub(crate) fn initialize(directory: Option<PathBuf>) {
    if let Some(directory) = directory {
        let _ = DIRECTORY.set(directory);
    }
}

#[cfg(target_os = "android")]
pub(crate) fn path(name: &str) -> io::Result<PathBuf> {
    DIRECTORY
        .get()
        .map(|directory| directory.join(name))
        .ok_or_else(|| io::Error::other("Android app-private storage is unavailable."))
}

#[cfg(target_os = "ios")]
pub(crate) fn path(name: &str) -> io::Result<PathBuf> {
    use std::{ffi::CStr, os::unix::ffi::OsStrExt};

    unsafe extern "C" {
        fn ox_mobile_private_directory() -> *const std::ffi::c_char;
    }
    let directory = unsafe { ox_mobile_private_directory() };
    if directory.is_null() {
        return Err(io::Error::other(
            "The iOS app-private storage directory is unavailable.",
        ));
    }
    let directory = unsafe { CStr::from_ptr(directory) };
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(directory.to_bytes())).join(name))
}

#[cfg(target_os = "ios")]
pub(crate) fn protect(path: &std::path::Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    unsafe extern "C" {
        fn ox_mobile_protect_private_path(path: *const std::ffi::c_char) -> bool;
    }
    let path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::other("The private storage path is not UTF-8."))?;
    if unsafe { ox_mobile_protect_private_path(path.as_ptr()) } {
        Ok(())
    } else {
        Err(io::Error::other(
            "iOS file protection could not be applied to the draft file.",
        ))
    }
}

#[cfg(target_os = "android")]
pub(crate) fn protect(_path: &std::path::Path) -> io::Result<()> {
    Ok(())
}
